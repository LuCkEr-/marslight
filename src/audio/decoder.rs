//! common-c negotiates individual streams and a coded-channel map. Opus
//! mapping family 1 alone cannot express the independent mono layout, and
//! the multistream convenience decoder cannot conceal a missing packet.

use opus_pure::{Error, OpusDecoder, packet};

use super::{AudioConfig, AudioOutputError, MAX_OPUS_FRAME_SAMPLES, is_opus_rate};

struct Stream {
    decoder: OpusDecoder,
    channels: usize,
    packet: Vec<u8>,
}

pub(super) struct Decoder {
    pub(super) channels: usize,
    pub(super) sample_rate: u32,
    pub(super) frame_size: usize,
    streams: Vec<Stream>,
    speaker_for_channel: [usize; 8],
    pcm: Vec<f32>,
}

impl Decoder {
    pub(super) fn new(config: AudioConfig) -> Result<Self, AudioOutputError> {
        use AudioOutputError::InvalidConfig;
        if !matches!(config.channel_count, 1 | 2 | 6 | 8) {
            return Err(InvalidConfig(format!(
                "unsupported channel count {}",
                config.channel_count
            )));
        }
        let channels = config.channel_count as usize;
        let sample_rate = config.sample_rate as u32;
        if !is_opus_rate(sample_rate) {
            return Err(InvalidConfig(format!(
                "unsupported Opus sample rate {}",
                config.sample_rate
            )));
        }
        if config.streams <= 0
            || config.coupled_streams < 0
            || config.coupled_streams > config.streams
            || config.streams.checked_add(config.coupled_streams) != Some(config.channel_count)
        {
            return Err(InvalidConfig("Opus stream counts are invalid".into()));
        }
        let frame_size = usize::try_from(config.samples_per_frame)
            .ok()
            .filter(|n| {
                (1..=MAX_OPUS_FRAME_SAMPLES).contains(n)
                    && *n <= sample_rate as usize * 120 / 1000
                    && n.is_multiple_of(sample_rate as usize / 400)
            })
            .ok_or_else(|| InvalidConfig("invalid samples_per_frame".into()))?;

        // common-c supplies speaker -> coded channel. Invert it once here
        // so each decoder writes directly to the correct speaker position.
        let mut speaker_for_channel = [usize::MAX; 8];
        for (speaker, &channel) in config.mapping[..channels].iter().enumerate() {
            let channel = usize::from(channel);
            if channel >= channels || speaker_for_channel[channel] != usize::MAX {
                return Err(InvalidConfig("invalid Opus channel mapping".into()));
            }
            speaker_for_channel[channel] = speaker;
        }

        let mut streams = Vec::with_capacity(config.streams as usize);
        for stream in 0..config.streams {
            let count = if stream < config.coupled_streams {
                2
            } else {
                1
            };
            streams.push(Stream {
                decoder: OpusDecoder::new(config.sample_rate, count)
                    .map_err(|error| AudioOutputError::Decoder(error.to_string()))?,
                channels: count,
                packet: Vec::new(),
            });
        }
        Ok(Self {
            channels,
            sample_rate,
            frame_size,
            streams,
            speaker_for_channel,
            pcm: vec![0.; frame_size * 2],
        })
    }

    pub(super) fn decode(&mut self, packet: &[u8], output: &mut [f32]) -> Result<usize, Error> {
        if self.streams.len() == 1 && self.speaker_for_channel[0] == 0 {
            return self.streams[0]
                .decoder
                .decode(packet, self.frame_size, output);
        }
        if output.len() < self.channels * self.frame_size {
            return Err(Error::InvalidArgument("short multistream output buffer"));
        }

        // Validate packet boundaries and durations before advancing any
        // stream. Only an entirely empty packet is a common-c loss notice.
        if !packet.is_empty() {
            let duration = packet::samples(packet, self.sample_rate as i32)?;
            if duration > self.frame_size {
                return Err(Error::InvalidPacket(
                    "audio frame exceeds negotiated duration",
                ));
            }
            let mut remaining = packet;
            let last = self.streams.len() - 1;
            for (i, stream) in self.streams.iter_mut().enumerate() {
                stream.packet.clear();
                if i == last {
                    stream.packet.extend_from_slice(remaining);
                } else {
                    remaining = unpack_stream(remaining, &mut stream.packet)?;
                }
                if packet::samples(&stream.packet, self.sample_rate as i32)? != duration {
                    return Err(Error::InvalidPacket("inconsistent Opus stream durations"));
                }
            }
        }

        let mut channel = 0;
        let mut frames = self.frame_size;
        for stream in &mut self.streams {
            // Passing an empty slice drives each decoder's own packet loss
            // concealment and keeps the individual histories in sync.
            let data = if packet.is_empty() {
                &[][..]
            } else {
                stream.packet.as_slice()
            };
            frames = stream
                .decoder
                .decode(data, self.frame_size, &mut self.pcm)?;
            for index in 0..stream.channels {
                let speaker = self.speaker_for_channel[channel + index];
                for (src, dst) in self.pcm[..frames * stream.channels]
                    .chunks_exact(stream.channels)
                    .zip(output.chunks_exact_mut(self.channels))
                {
                    dst[speaker] = src[index];
                }
            }
            channel += stream.channels;
        }
        Ok(frames)
    }
}

fn byte(input: &mut &[u8]) -> Result<usize, Error> {
    let (&next, rest) = input
        .split_first()
        .ok_or(Error::InvalidPacket("truncated stream header"))?;
    *input = rest;
    Ok(usize::from(next))
}

fn frame_length(input: &mut &[u8]) -> Result<usize, Error> {
    let length = byte(input)?;
    Ok(if length < 252 {
        length
    } else {
        length + 4 * byte(input)?
    })
}

/// Remove just the explicit last-frame length from a self-delimited packet
/// (RFC 6716 Appendix B). Preserve the TOC, VBR lengths and padding verbatim.
/// The final stream in a multistream packet has ordinary Opus framing.
fn unpack_stream<'a>(input: &'a [u8], ordinary: &mut Vec<u8>) -> Result<&'a [u8], Error> {
    let frames = packet::frame_count(input)?;
    let mut rest = input;
    let code = byte(&mut rest)? & 3;
    let mut padding = 0usize;
    let mut vbr = code == 2;
    if code == 3 {
        let flags = byte(&mut rest)?;
        vbr = flags & 0x80 != 0;
        if flags & 0x40 != 0 {
            loop {
                let size = byte(&mut rest)?;
                padding = padding
                    .checked_add(size.min(254))
                    .filter(|&n| n <= rest.len())
                    .ok_or(Error::InvalidPacket("invalid stream padding"))?;
                if size != 255 {
                    break;
                }
            }
        }
    }
    let mut bytes = 0;
    if vbr {
        for _ in 1..frames {
            bytes += frame_length(&mut rest)?;
        }
    }
    let header = &input[..input.len() - rest.len()];
    bytes += frame_length(&mut rest)? * if vbr { 1 } else { frames };
    if bytes > rest.len().saturating_sub(padding) || padding > rest.len() {
        return Err(Error::InvalidPacket("truncated Opus stream"));
    }
    let (body, next) = rest.split_at(bytes + padding);
    ordinary.extend_from_slice(header);
    ordinary.extend_from_slice(body);
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opus_pure::Repacketizer;

    #[test]
    fn self_delimited_cbr_and_vbr_agree_with_the_opus_repacketizer() {
        for lengths in [&[1][..], &[2, 2], &[1, 252], &[2, 2, 2], &[2, 257, 3, 1275]] {
            let mut opus = Repacketizer::new();
            for &length in lengths {
                let mut frame = vec![0xe8];
                frame.resize(length + 1, 0x55);
                opus.cat(&frame).unwrap();
            }
            let mut stream = opus.out_self_delimited().unwrap();
            for i in 0..stream.len() {
                assert!(unpack_stream(&stream[..i], &mut Vec::new()).is_err());
            }
            stream.extend_from_slice(&[0xe8, 0x42]);
            let mut ordinary = Vec::new();
            assert_eq!(unpack_stream(&stream, &mut ordinary).unwrap(), [0xe8, 0x42]);
            assert_eq!(ordinary, opus.out().unwrap());
        }
    }

    #[test]
    fn padded_stream_keeps_its_padding_without_consuming_the_following_stream() {
        let header = [0xeb, 0x41, 255, 1];
        let mut stream = header.to_vec();
        stream.extend_from_slice(&[2, 0x55, 0x66]);
        stream.extend_from_slice(&[0; 255]);
        stream.push(0xe8);
        let mut ordinary = Vec::new();
        assert_eq!(unpack_stream(&stream, &mut ordinary).unwrap(), [0xe8]);
        assert_eq!(ordinary[..4], header);
        assert_eq!(ordinary[4..6], [0x55, 0x66]);
        assert_eq!(ordinary.len(), 4 + 2 + 255);
        assert!(unpack_stream(&stream[..stream.len() - 2], &mut Vec::new()).is_err());
    }
}
