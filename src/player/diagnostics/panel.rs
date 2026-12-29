//! The panel with the measurements of one stream, and their wording.

use super::{Diagnostics, Interval, Issue, Snapshot};
use crate::{
    elements::{row, stack},
    theme::{ACCENT, BACKGROUND, BORDER, MUTED, SURFACE, TEXT, WARNING},
};
use gpui::{Bounds, SharedString, div, prelude::*, px, rgb, size};
use gpui_kit::StyledExt;
use marslight::{
    native_runtime::PlaybackStats, protocol::StreamSettings, streaming::BitrateRecommendation,
};

const NETWORK: u32 = 0x85cbfc;
const DECODER: u32 = 0xffae81;

// A stream can repaint 120+ times per second. Format the panel and build the
// time buckets only when a new sample arrives or the panel changes size.
pub(super) struct Panel {
    profile: SharedString,
    columns: [Column; 3],
    note: SharedString,
    warning: bool,
}

struct Column {
    name: &'static str,
    color: u32,
    current: SharedString,
    points: [Option<f32>; 60],
    detail: Vec<SharedString>,
}

fn number(value: Option<u32>) -> String {
    value.map_or_else(|| "—".into(), |n| n.to_string())
}

fn duration(value: Option<f64>) -> String {
    value.map_or_else(|| "—".into(), |ms| format!("{ms:.1} ms"))
}

fn audio_status(
    _playback: PlaybackStats,
    preview: bool,
    gaps: Option<f64>,
    drops: Option<f64>,
) -> String {
    match (gaps, drops) {
        (Some(gap), Some(drop)) => format!("Audio gaps {gap:.0} ms · {drop:.0} ms cut"),
        _ if preview => "Audio off in local preview".into(),
        #[cfg(feature = "audio-output")]
        _ if _playback.audio.is_some() => "Audio gaps —".into(),
        _ => "Audio output unavailable".into(),
    }
}

/// The sound waiting in this client for its device, and the packets that
/// never got that far.
fn audio_delivery(_playback: PlaybackStats, lost: Option<u32>, rejected: Option<u32>) -> String {
    #[cfg(feature = "audio-output")]
    let queued = _playback
        .audio
        .and_then(|audio| (audio.queued_frames * 1000).checked_div(audio.sample_rate.into()));
    #[cfg(not(feature = "audio-output"))]
    let queued: Option<u64> = None;
    let mut line = match queued {
        Some(ms) => format!("Audio buffer {ms} ms · {} lost", number(lost)),
        None => format!("Audio buffer — · {} lost", number(lost)),
    };
    if let Some(rejected) = rejected.filter(|count| *count > 0) {
        line += &format!(" · {rejected} rejected");
    }
    line
}

fn decode_trouble(missing: u64, errors: u64, overflows: u64) -> String {
    let mut line = format!("{missing} missing · {errors} errors");
    if overflows > 0 {
        line += &format!(" · {overflows} overflows");
    }
    line
}

fn profile(playback: PlaybackStats, (w, h): (u16, u16), fps: u16, compact: bool) -> String {
    let codec = playback.codec.unwrap_or("—");
    let decoder = playback.decoder.unwrap_or("—");
    if compact {
        format!("Codec {codec}   ·   Decoder {decoder}   ·   {w}×{h}")
    } else {
        format!("Codec {codec}     Decoder {decoder}     {w} × {h}     {fps} FPS target")
    }
}

impl Issue {
    fn message(self, advice: Option<BitrateRecommendation>) -> String {
        match self {
            Self::Delivery => "Unstable delivery · Check host load and network latency.".into(),
            Self::Loss => match advice {
                Some(r) => format!(
                    "Network loss · Try {} Mbps or use a wired connection.",
                    r.recommended_mbps
                ),
                None => "Network loss · Reduce bitrate or check your connection.".into(),
            },
            Self::Latency => "High or unstable RTT · Check Wi-Fi and competing traffic.".into(),
            Self::Codec => "Decode errors · Try H.264 and check hardware acceleration.".into(),
            Self::Decode => "Slow decode · Try a lower resolution or another codec.".into(),
            Self::Host => "Slow host processing · Lower host resolution or FPS.".into(),
            Self::Gaps => "Missing frames · Check host load and network loss.".into(),
            Self::Display => "Drawing behind decode · Try fewer streams or lower FPS.".into(),
            Self::Audio => "Audio gaps · Check output device and connection.".into(),
        }
    }
}

impl Diagnostics {
    fn series(&self, minimum: f32, read: impl Fn(&Interval) -> Option<f64>) -> [Option<f32>; 60] {
        let mut points = [None; 60];
        let Some(now) = self.previous else {
            return points;
        };
        let mut scale = minimum;
        for sample in &self.history {
            let age = now.at.saturating_duration_since(sample.at).as_secs() as usize;
            if age < points.len()
                && let Some(value) = read(sample)
            {
                scale = scale.max(value as f32);
                points[59 - age] = Some(value as f32);
            }
        }
        points.map(|value| value.map(|n| n / scale))
    }

    fn format_panel(
        &self,
        s: &Interval,
        now: Snapshot,
        frame: (u16, u16),
        settings: StreamSettings,
        advice: Option<BitrateRecommendation>,
        compact: bool,
    ) -> Panel {
        let fps = settings.fps.max(1);
        let budget = 1000. / f32::from(fps);
        let peak = self.history.iter().filter_map(|s| s.rtt_ms).max();
        // Keep a brief spike discoverable if the user was in clean fullscreen
        // when it happened. Never present an older observation as current.
        let warning = self.history.iter().rev().find_map(|sample| {
            sample
                .issue(fps)
                .map(|issue| (s.at.saturating_duration_since(sample.at).as_secs(), issue))
        });
        let note = match warning {
            Some((0, issue)) => issue.message(advice),
            Some((age, issue)) => format!("{age}s ago   ·   {}", issue.message(None)),
            None if compact => "60 s history   ·   Rates and errors update every second".into(),
            None => "Last 60 seconds    ·    Each bar shows one second. Gaps mean no measurement was available.".into(),
        };
        let audio = audio_status(
            now.playback,
            now.local_preview,
            s.audio_gap_ms,
            s.audio_drop_ms,
        );
        let drawn = s
            .drawn
            .map_or_else(|| "—".into(), |v| format!("{v:.1} FPS"));
        let cols = [
            Column {
                name: "Network",
                color: NETWORK,
                current: s
                    .rtt_ms
                    .map_or_else(|| "RTT —".into(), |v| format!("{v} ms RTT").into()),
                points: self.series(10., |p| p.rtt_ms.map(f64::from)),
                detail: vec![
                    format!(
                        "Variation {} ms · Peak {} ms",
                        number(s.variation_ms),
                        number(peak)
                    )
                    .into(),
                    format!(
                        "{:.2} / {} Mbps video",
                        s.mbps,
                        now.playback.bitrate_mbps.unwrap_or(settings.bitrate_mbps)
                    )
                    .into(),
                    format!(
                        "{} packets lost · {} repaired",
                        number(s.unrecovered),
                        number(s.repaired)
                    )
                    .into(),
                ],
            },
            Column {
                name: "Decode",
                color: DECODER,
                current: duration(s.decode_ms).into(),
                points: self.series(budget, |p| p.decode_ms),
                detail: vec![
                    format!("Host {} · Budget {budget:.1} ms", duration(s.host_ms)).into(),
                    format!("{:.1} in · {:.1} decoded FPS", s.incoming, s.decoded).into(),
                    decode_trouble(s.missing, s.decode_errors, s.overflows).into(),
                    format!("Receive to decode {}", duration(s.queue_ms)).into(),
                ],
            },
            Column {
                name: "Playback",
                color: ACCENT,
                current: drawn.into(),
                points: self.series(f32::from(fps), |p| p.drawn),
                detail: vec![
                    format!(
                        "{} frames · {} replaced",
                        now.playback.decoded_frames, s.replaced
                    )
                    .into(),
                    audio_delivery(now.playback, s.audio_lost, s.audio_rejected).into(),
                    audio.into(),
                    format!("Decode to draw {}", duration(s.draw_ms)).into(),
                ],
            },
        ];
        Panel {
            profile: profile(now.playback, frame, fps, compact).into(),
            columns: cols,
            note: note.into(),
            warning: warning.is_some(),
        }
    }

    pub(crate) fn panel(
        &self,
        (width, height): (f32, f32),
        frame: (u16, u16),
        settings: StreamSettings,
        advice: Option<BitrateRecommendation>,
    ) -> gpui::Div {
        let compact = width < 820. || height < 360.;
        let margin = if compact { 8. } else { 12. };
        let container = stack()
            .absolute()
            .left(px(margin))
            .right(px(margin))
            .bottom(px(margin))
            .rounded_md()
            .border_1()
            .border_color(rgb(BORDER))
            .bg(rgb(BACKGROUND))
            .p(px(if compact { 9. } else { 14. }))
            .gap(px(if compact { 4. } else { 8. }))
            .text_size(px(if compact { 11. } else { 13. }))
            .line_height(px(if compact { 15. } else { 19. }))
            .text_color(rgb(TEXT))
            .overflow_hidden();
        let Some((now, sample)) = self
            .previous
            .zip(self.history.back())
            .filter(|(now, s)| now.at == s.at)
        else {
            return container.child("Stream diagnostics · Collecting the first second…");
        };
        let panel = self.panels[usize::from(compact)]
            .get_or_init(|| self.format_panel(sample, now, frame, settings, advice, compact));
        container
            .child(
                row()
                    .gap_3()
                    .child(
                        div()
                            .flex_none()
                            .font_semibold()
                            .child("Stream diagnostics"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(rgb(MUTED))
                            .child(panel.profile.clone()),
                    ),
            )
            .child(
                row()
                    // Columns differ in length. Their charts share a line.
                    .items_start()
                    .gap(px(if compact { 10. } else { 22. }))
                    .children(panel.columns.iter().map(|column| column.render(compact))),
            )
            .child(
                div()
                    .w_full()
                    .text_color(rgb(if panel.warning { WARNING } else { MUTED }))
                    .child(panel.note.clone()),
            )
    }
}

impl Column {
    fn render(&self, compact: bool) -> gpui::Div {
        let color = self.color;
        let points = self.points;
        // A single paint pass keeps real gaps in the series without creating
        // 180 individual layout elements per player and frame.
        let chart = gpui::canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let step = f32::from(bounds.size.width) / points.len() as f32;
                let height = f32::from(bounds.size.height);
                for (i, point) in points.iter().enumerate() {
                    let Some(value) = point else { continue };
                    let h = (value * height).round().max(2.);
                    let left = (i as f32 * step).floor();
                    let w = (((i + 1) as f32 * step).floor() - left - 1.).max(1.);
                    let origin = bounds.origin + gpui::point(px(left), px(height - h));
                    window.paint_quad(gpui::fill(
                        Bounds::new(origin, size(px(w), px(h))),
                        rgb(color),
                    ));
                }
            },
        )
        .w_full()
        .h(px(if compact { 20. } else { 32. }));
        stack()
            .flex_1()
            .min_w_0()
            .gap(px(if compact { 2. } else { 4. }))
            .child(
                row()
                    .justify_between()
                    .child(div().font_semibold().child(self.name))
                    .child(
                        div()
                            .text_color(rgb(color))
                            .font_semibold()
                            .child(self.current.clone()),
                    ),
            )
            .child(div().w_full().bg(rgb(SURFACE)).child(chart))
            .children(
                self.detail
                    .iter()
                    .map(|line| div().truncate().text_color(rgb(MUTED)).child(line.clone())),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(feature = "audio-output")]
    fn an_open_output_needs_two_samples_before_reporting_gaps() {
        let playback = PlaybackStats {
            audio: Some(Default::default()),
            ..Default::default()
        };
        assert_eq!(audio_status(playback, false, None, None), "Audio gaps —");
        assert_eq!(
            audio_status(playback, false, Some(2.), Some(0.)),
            "Audio gaps 2 ms · 0 ms cut"
        );
    }

    #[test]
    #[cfg(feature = "audio-output")]
    fn the_audio_buffer_is_the_measured_queue_and_not_a_guess_without_a_device() {
        let mut playback = PlaybackStats::default();
        assert_eq!(
            audio_delivery(playback, None, None),
            "Audio buffer — · — lost"
        );
        playback.audio = Some(marslight::audio::AudioPlaybackStats {
            queued_frames: 576,
            sample_rate: 48_000,
            ..Default::default()
        });
        assert_eq!(
            audio_delivery(playback, Some(0), Some(0)),
            "Audio buffer 12 ms · 0 lost"
        );
        assert_eq!(
            audio_delivery(playback, Some(3), Some(2)),
            "Audio buffer 12 ms · 3 lost · 2 rejected"
        );
    }

    #[test]
    fn overflows_take_room_only_once_there_are_any() {
        assert_eq!(decode_trouble(0, 0, 0), "0 missing · 0 errors");
        assert_eq!(
            decode_trouble(3, 1, 2),
            "3 missing · 1 errors · 2 overflows"
        );
    }

    #[test]
    fn va_api_is_the_decoder_and_does_not_replace_the_negotiated_codec() {
        for codec in ["AV1", "HEVC", "H.264"] {
            let mut playback = PlaybackStats {
                codec: Some(codec),
                decoder: Some("VA-API"),
                ..Default::default()
            };
            for compact in [true, false] {
                let text = profile(playback, (3840, 2160), 60, compact);
                assert!(text.contains(&format!("Codec {codec}")));
                assert!(text.contains("Decoder VA-API"));
            }
            playback.decoder = Some("Software");
            let text = profile(playback, (3840, 2160), 60, true);
            assert!(text.contains("Decoder Software") && text.contains(codec));
        }
    }
}
