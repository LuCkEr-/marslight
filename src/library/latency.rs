//! How long the selected computer took to answer during the last minute.

use super::{Library, Page};
use crate::{
    elements::{label, row, stack},
    theme::{ACCENT, BORDER, DANGER, MUTED, WARNING},
};
use gpui::{Context, Timer, div, prelude::*, px, rgb};
use marslight::discovery::{HostAvailability, HostId};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sample {
    Empty,
    Timeout,
    Latency(u32),
}

#[derive(Default)]
pub(super) struct History(VecDeque<(Instant, Sample)>);

impl History {
    fn push(&mut self, time: Instant, latency_us: Option<u32>) {
        self.0
            .push_back((time, latency_us.map_or(Sample::Timeout, Sample::Latency)));
        while self.0.len() > 60
            || self
                .0
                .front()
                .is_some_and(|(t, _)| time.duration_since(*t).as_secs() >= 60)
        {
            self.0.pop_front();
        }
    }

    fn buckets(&self, now: Instant) -> [Sample; 60] {
        let mut points = [Sample::Empty; 60];
        for (t, value) in &self.0 {
            let age = now.saturating_duration_since(*t).as_secs();
            if age < 60 {
                points[59 - age as usize] = *value;
            }
        }
        points
    }
}

fn display_latency(us: u32) -> String {
    if us < 10 {
        "<0.01 ms".to_owned()
    } else if us < 1000 {
        format!("{:.2} ms", f64::from(us) / 1000.)
    } else {
        format!("{:.1} ms", f64::from(us) / 1000.)
    }
}

impl Library {
    pub(super) fn start_latency_poll(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |view, cx| {
            loop {
                let started = Instant::now();
                let Ok(target) = view.update(cx, |library, _| {
                    if library.page != Page::Library || library.busy {
                        return None;
                    }
                    library
                        .selected()
                        .filter(|h| h.availability != HostAvailability::Offline)
                        .map(|host| (library.manager.clone(), host.id, host.address.clone()))
                }) else {
                    break;
                };
                if let Some((manager, id, address)) = target {
                    let latency = cx
                        .background_executor()
                        .spawn(async move { manager.measure_latency_us(&address).ok() })
                        .await;
                    if view
                        .update(cx, |library, cx| {
                            if library.page == Page::Library && library.selected_host == Some(id) {
                                library
                                    .latency_history
                                    .entry(id)
                                    .or_default()
                                    .push(started, latency);
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Timer::after(Duration::from_secs(1).saturating_sub(started.elapsed())).await;
            }
        })
        .detach();
    }

    /// How long the computer took to answer during the last minute.
    pub(super) fn latency_card(&self, id: HostId) -> impl IntoElement {
        let points = self
            .latency_history
            .get(&id)
            .map_or([Sample::Empty; 60], |history| {
                history.buckets(Instant::now())
            });
        let mut times: Vec<_> = points
            .iter()
            .filter_map(|sample| match sample {
                Sample::Latency(us) => Some(*us),
                _ => None,
            })
            .collect();
        times.sort_unstable();
        let timeout_count = points.iter().filter(|s| **s == Sample::Timeout).count();
        let (latest, latest_color) = match points.last() {
            Some(Sample::Latency(us)) => (display_latency(*us), ACCENT),
            Some(Sample::Timeout) => ("Timed out".to_string(), WARNING),
            _ => ("Measuring…".to_string(), MUTED),
        };
        let maximum = times.last().copied().unwrap_or_default();
        let summary = if timeout_count > 0 {
            format!("{timeout_count} missed")
        } else if times.is_empty() {
            "TCP connection time".to_owned()
        } else {
            format!(
                "Median {}   ·   Peak {}",
                display_latency(times[times.len() / 2]),
                display_latency(maximum)
            )
        };
        stack()
            .px_5()
            .pt_3()
            .pb_4()
            .gap_2()
            .flex_none()
            .child(
                row()
                    .justify_between()
                    .child(label("Network"))
                    .child(div().text_sm().text_color(rgb(latest_color)).child(latest)),
            )
            .child(
                div()
                    .flex()
                    .gap(px(1.))
                    .h(px(42.))
                    .items_end()
                    .children(points.map(|sample| latency_bar(sample, maximum))),
            )
            .child(
                row()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .child("60s ago")
                    .child("Now"),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child(summary),
            )
    }
}

/// One second of the latency chart. A gap means no measurement was made, and a
/// red tick means we tried but failed to open the control socket.
fn latency_bar(sample: Sample, maximum: u32) -> gpui::Div {
    let (height, color) = match sample {
        Sample::Empty => (2., BORDER),
        Sample::Timeout => (8., DANGER),
        Sample::Latency(us) => (
            4. + 34. * us as f32 / maximum.max(1000) as f32,
            if us >= 100_000 {
                DANGER
            } else if us >= 50_000 {
                WARNING
            } else {
                ACCENT
            },
        ),
    };
    div().flex_1().h(px(height)).rounded_sm().bg(rgb(color))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_buckets_include_timeouts_and_expire_on_wall_time() {
        let start = Instant::now();
        let mut history = History::default();
        history.push(start, Some(325));
        history.push(start + Duration::from_secs(2), None);
        history.push(start + Duration::from_secs(3), Some(1307));
        let buckets = history.buckets(start + Duration::from_secs(60));
        assert_eq!(buckets[0], Sample::Empty);
        assert_eq!(buckets[1], Sample::Timeout);
        assert_eq!(buckets[2], Sample::Latency(1307));
        assert_eq!(buckets[59], Sample::Empty);
        assert_eq!(display_latency(325), "0.33 ms");
        assert_eq!(display_latency(2), "<0.01 ms");
    }
}
