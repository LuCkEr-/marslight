//! Two short streams in which pictures can get lost, for every decoder.
//!
//! A blue square moves right over red, on 256x256 pixels because some GPUs
//! decode nothing much smaller.

use super::DecodedVideoFrame;

pub(crate) struct LossClip {
    units: [&'static str; 5],
    /// The pictures that no later one refers to.
    lost: [usize; 2],
    /// The next picture refers to this one.
    needed: usize,
}

/// What a host sends that repairs a loss: number 3 refers to the keyframe
/// while 1 and 2 were still valid references until then. Encoded by libx265 in
/// two runs that share the keyframe, once with 1 and 2 and once with 3 and 4
/// following it. The last two then got their real numbers in the slice header.
#[cfg(feature = "software-hevc")]
pub(crate) const HEVC: LossClip = LossClip {
    units: [
        concat!(
            "AAAAAUABDAH//wFgAAADAJAAAAMAAAMAP7oCQAAAAAFCAQEBYAAAAwCQAAADAAADAD+gCAgEBZbq",
            "SRtpmgIAAAMAAgAAAwB4EAAAAAFEAcFytiJAAAAAASgBrwtg+sarf/w7G9VEGao/9dqcocuY42mw",
            "Gw+H/4OC3OGn5c5EStqSwACBnxeAAAADAAAEjA=="
        ),
        "AAAAAQIB0Al8IZCm78suIF4g81tWAo4LkrSHC8BpdEA=",
        "AAAAAQIB0BH/CGQogPsvG24uTj2pD21EcxD1jOldxeKTIA==",
        "AAAAAQIB0BlfCGQxgPJoYc7vCq+eJK1ET78Hc/eVX/osCc2af5Ip84sBNogZEA==",
        "AAAAAQIB0CH3whkKIPrYmlppY223EYl1XzReX6FVkpZ0cA==",
    ],
    lost: [1, 2],
    needed: 3,
};

/// SVT-AV1 with `pred-struct=1:hierarchical-levels=2`. Nothing refers to the
/// pictures with odd numbers.
#[cfg(feature = "software-av1")]
pub(crate) const AV1: LossClip = LossClip {
    units: [
        concat!(
            "EgAKCwAAAAO///jV8wCAMlYQAI8gEkiCAgAAEAHFeTBZTXQ0vaFbRwhZ4VqOmepQZWBRckPXnNYo",
            "SEbnZIEqfu6xoS6xU1WfjIVk7eMNKG45EsROoB68RQS3ampBz87dFa9W3jsyuA=="
        ),
        "EgAyJDACAAkkkipkAAAAgAACAJBLMkF0kbG1t9Cb4yrkMFQHNrT1QA==",
        "EgAyGTAEAgkkkipagAABAAACAJBLMwLUct0FS4A=",
        "EgAyFDAGAA022yphgAAAgAADAACiKaSM",
        "EgAyGTAIAEkkkipLgAABAAAGAJBLMllxtf42XVo=",
    ],
    lost: [1, 3],
    needed: 2,
};

impl LossClip {
    /// `new` makes a decoder that takes a unit and its number, and returns the
    /// picture or nothing after an error.
    pub(crate) fn check<D>(&self, new: impl Fn() -> D)
    where
        D: FnMut(&[u8], i32) -> Option<DecodedVideoFrame>,
    {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let decode = |missing: &[usize]| -> Vec<Option<Vec<u8>>> {
            let mut decoder = new();
            let units = self.units.iter().enumerate();
            let pictures = units.map(|(number, unit)| {
                if missing.contains(&number) {
                    return None;
                }
                let unit = STANDARD.decode(unit).unwrap();
                let frame = decoder(&unit, number as i32)?;
                assert_eq!(frame.frame_number, number as i32);
                Some(frame.pixels.into_rgba().unwrap())
            });
            pictures.collect()
        };
        let whole = decode(&[]);
        for (number, picture) in whole.iter().enumerate() {
            let picture = picture.as_ref().expect("a picture for each unit");
            for column in 0..8 {
                let at = (96 * 256 + 32 * column + 16) * 4;
                let square = (number + 1..number + 3).contains(&column);
                let blue = picture[at + 2] > 180;
                assert_eq!(blue, square, "picture {number}, column {column}");
            }
        }
        for (number, picture) in decode(&self.lost).iter().enumerate() {
            if !self.lost.contains(&number) {
                assert!(*picture == whole[number], "picture {number} after a loss");
            }
        }
        // Otherwise the comparison above would not say much.
        let next = self.needed + 1;
        assert!(decode(&[self.needed])[next] != whole[next]);
    }
}
