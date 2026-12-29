//! One red 256x256 keyframe for each format that a GPU may or may not decode.
//! That is larger than the minimum of any GPU.

use super::*;

const H264: &str = concat!(
    "AAAAAWdkABWsTCIIBDYCIAAAAwAgAAAPEeLFwjAAAAABaOhDDyyLAAABZYiCAl/+6Mn8yysv49Q3",
    "s0Yps0mnHMI9HTDq9Ryj5DaMReURFNVE3hEI18BtiMaDgAAAfoCMQSrO3tQxCcqEgQ=="
);
const HEVC: &str = concat!(
    "AAAAAUABDAH//wFgAAADAJAAAAMAAAMAP7oCQAAAAAFCAQEBYAAAAwCQAAADAAADAD+gCAgEBZbp",
    "KTC8BaAgAAADACAAAAeBAAAAAUQBwHGBEgAAASgBreDHp/+Gq/+64pd1sj7w8j64R21AAAADAAAD",
    "AAADAAADAAADAOOA"
);
const AV1: &str = concat!(
    "EgAKCwAAAAO///m18gCAMiwQAIQAAgggiAAAwbTlwaJQPsjWXf+nmF4pL6I37zs2wbQ7SLcAvR21",
    "9HWhEA=="
);
// The two for HDR come from FFmpeg with the source `color=red:s=256x256`, one
// frame of yuv420p10le, and these encoders. A stream carries HDR10 colors on
// top, but those do not decide whether a GPU can decode it.
// `-c:v libx265 -preset medium -tune zerolatency -profile:v main10
//  -x265-params info=0:crf=45`
const HEVC_10BIT: &str = concat!(
    "AAAAAUABDAH//wIgAAADAJAAAAMAAAMAPJKAkAAAAAFCAQECIAAAAwCQAAADAAADADygCAgEBNlk",
    "qSTK8BaAgAAAAwCAAAAMhAAAAAFEAcFytCJAAAABKAGvBBj8qXCf+Uz9mysn2YVRm7ETcPYxWUAA",
    "AAMAAAMAABzQ"
);
// `-c:v libaom-av1 -usage good -cpu-used 4 -crf 60 -b:v 0`
const AV1_10BIT: &str = "EgAKCwAAAAO///m184CAMhoQAJ4AAACwBICACRj1nm5lG/ZNnEviL1NkpQ==";
#[cfg(marslight_ffmpeg)]
const HEVC_444_8BIT: &str = concat!(
    "AAAAAUABDAH//wQIAAADAJ4IAAADAAA/moCQAAAAAUIBAQQIAAADAJ4IAAADAAA/kAEBAICyzVJI",
    "214C0BAAAAMAEAAAAwPAgAAAAAFEAcFyhgxiJAAAASgBr3jrANH/+Ixf/LnsPpcc/rf22vgoKjI0",
    "ADHA8xFAAAADAAADAAADAA1o"
);
#[cfg(marslight_ffmpeg)]
const HEVC_444_10BIT: &str = concat!(
    "AAAAAUABDAH//wQIAAADAJwIAAADAAA/moCQAAAAAUIBAQQIAAADAJwIAAADAAA/kAEBAICbLNUk",
    "jbXgLQEAAAMAAQAAAwA8CAAAAAFEAcFyhgxiJAAAASgBr3jrANH/+Ixf/LnsPpcZQvO4TvSkJZBF",
    "GYDAEWAtAcwAAAMAAAMAAAMAAI+A"
);
pub(super) const PROBES: &[(u32, VideoCodec, &str)] = &[
    (SERVER_CODEC_H264, VideoCodec::H264, H264),
    (SERVER_CODEC_H265, VideoCodec::Hevc, HEVC),
    (SERVER_CODEC_AV1_MAIN8, VideoCodec::Av1, AV1),
    (SERVER_CODEC_H265_MAIN10, VideoCodec::Hevc, HEVC_10BIT),
    (SERVER_CODEC_AV1_MAIN10, VideoCodec::Av1, AV1_10BIT),
    // Media Foundation is only ever asked for 4:2:0 pictures.
    #[cfg(marslight_ffmpeg)]
    (SERVER_CODEC_H265_REXT8_444, VideoCodec::Hevc, HEVC_444_8BIT),
    #[cfg(marslight_ffmpeg)]
    (
        SERVER_CODEC_H265_REXT10_444,
        VideoCodec::Hevc,
        HEVC_444_10BIT,
    ),
];
