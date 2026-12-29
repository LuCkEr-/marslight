//! Rumble levels from the host and their playback on real controllers.

use std::collections::{HashMap, hash_map::Entry};

use crate::session::NativeEvent;

const SLOTS: usize = 16;

/// Body and trigger rumble arrive in separate messages. Keep both, or a
/// message that stops the triggers would also stop a running body effect.
#[derive(Debug, Clone, Copy, Default)]
struct HostRumble {
    low_frequency: u16,
    high_frequency: u16,
    triggers: u16,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct MotorLevels {
    pub(super) strong: u16,
    pub(super) weak: u16,
}

impl MotorLevels {
    pub(super) fn max(self, other: Self) -> Self {
        Self {
            strong: self.strong.max(other.strong),
            weak: self.weak.max(other.weak),
        }
    }
}

impl HostRumble {
    /// The heavy motor in the left grip plays low frequencies. gilrs cannot
    /// reach trigger motors, so their light effects share the light motor.
    fn motors(self) -> MotorLevels {
        MotorLevels {
            strong: self.low_frequency,
            weak: self.high_frequency.max(self.triggers),
        }
    }
}

/// The latest levels for each controller slot. They belong to one period of
/// controller ownership, so rumble meant for an earlier owner never plays.
#[derive(Default)]
pub(in crate::native_runtime) struct RumbleLevels {
    revision: u64,
    slots: [HostRumble; SLOTS],
}

impl RumbleLevels {
    pub(super) fn record(&mut self, revision: u64, event: &NativeEvent) {
        if self.revision != revision {
            *self = Self {
                revision,
                ..Self::default()
            };
        }
        match *event {
            NativeEvent::Rumble {
                controller_number,
                low_frequency,
                high_frequency,
            } => {
                if let Some(slot) = self.slots.get_mut(usize::from(controller_number)) {
                    slot.low_frequency = low_frequency;
                    slot.high_frequency = high_frequency;
                }
            }
            NativeEvent::TriggerRumble {
                controller_number,
                left,
                right,
            } => {
                if let Some(slot) = self.slots.get_mut(usize::from(controller_number)) {
                    slot.triggers = left.max(right);
                }
            }
            _ => {}
        }
    }

    pub(super) fn motors(&self, revision: u64, slot: u8) -> MotorLevels {
        if self.revision != revision {
            return MotorLevels::default();
        }
        self.slots
            .get(usize::from(slot))
            .map_or_else(MotorLevels::default, |rumble| rumble.motors())
    }

    /// A controller that takes over a slot starts silent.
    pub(super) fn clear(&mut self, slot: u8) {
        if let Some(rumble) = self.slots.get_mut(usize::from(slot)) {
            *rumble = HostRumble::default();
        }
    }
}

/// gilrs mutes an effect whose gain is under 5%. Playing a quiet effect with
/// a gain of up to 16 keeps faint rumble audible.
const BASE_LEVEL: u16 = 4096;

fn gain(level: u16) -> f32 {
    f32::from(level) / f32::from(BASE_LEVEL)
}

struct Motors {
    strong: gilrs::ff::Effect,
    weak: gilrs::ff::Effect,
    playing: MotorLevels,
}

/// One endless effect per motor, adjusted through its gain. gilrs never
/// reuses effect ids, so an effect per host message would grow without end.
#[derive(Default)]
pub(super) struct RumbleOutput {
    pads: HashMap<usize, Motors>,
}

impl RumbleOutput {
    pub(super) fn play(&mut self, gilrs: &mut gilrs::Gilrs, pad: usize, levels: MotorLevels) {
        let motors = match self.pads.entry(pad) {
            Entry::Occupied(motors) => motors.into_mut(),
            Entry::Vacant(_) if levels == MotorLevels::default() => return,
            Entry::Vacant(vacant) => match Motors::open(gilrs, pad) {
                Some(motors) => vacant.insert(motors),
                None => return,
            },
        };
        if motors.playing != levels {
            motors.playing = levels;
            let _ = motors.strong.set_gain(gain(levels.strong));
            let _ = motors.weak.set_gain(gain(levels.weak));
        }
    }
}

impl Motors {
    fn open(gilrs: &mut gilrs::Gilrs, pad: usize) -> Option<Self> {
        use gilrs::ff::{BaseEffect, BaseEffectType, EffectBuilder};
        let (id, _) = gilrs.gamepads().find(|(id, _)| usize::from(*id) == pad)?;
        let mut effect = |kind| {
            let effect = EffectBuilder::new()
                .gamepads(&[id])
                .gain(0.0)
                .add_effect(BaseEffect {
                    kind,
                    ..BaseEffect::default()
                })
                .finish(gilrs)
                .ok()?;
            effect.play().ok()?;
            Some(effect)
        };
        Some(Self {
            strong: effect(BaseEffectType::Strong {
                magnitude: BASE_LEVEL,
            })?,
            weak: effect(BaseEffectType::Weak {
                magnitude: BASE_LEVEL,
            })?,
            playing: MotorLevels::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(low_frequency: u16, high_frequency: u16) -> NativeEvent {
        NativeEvent::Rumble {
            controller_number: 1,
            low_frequency,
            high_frequency,
        }
    }

    fn triggers(left: u16, right: u16) -> NativeEvent {
        NativeEvent::TriggerRumble {
            controller_number: 1,
            left,
            right,
        }
    }

    fn levels(strong: u16, weak: u16) -> MotorLevels {
        MotorLevels { strong, weak }
    }

    #[test]
    fn low_frequencies_drive_the_heavy_motor_and_high_the_light_one() {
        let mut rumble = RumbleLevels::default();
        rumble.record(0, &body(0xffff, 0));
        assert_eq!(rumble.motors(0, 1), levels(0xffff, 0));
        rumble.record(0, &body(0, 0x1234));
        assert_eq!(rumble.motors(0, 1), levels(0, 0x1234));
        assert_eq!(rumble.motors(0, 0), levels(0, 0));
    }

    #[test]
    fn stopping_the_triggers_leaves_body_rumble_playing() {
        let mut rumble = RumbleLevels::default();
        rumble.record(0, &body(500, 200));
        rumble.record(0, &triggers(100, 900));
        assert_eq!(rumble.motors(0, 1), levels(500, 900));
        rumble.record(0, &triggers(0, 0));
        assert_eq!(rumble.motors(0, 1), levels(500, 200));
        rumble.record(0, &triggers(50, 0));
        rumble.record(0, &body(0, 0));
        assert_eq!(rumble.motors(0, 1), levels(0, 50));
    }

    #[test]
    fn rumble_never_outlives_its_owner_or_its_controller() {
        let mut rumble = RumbleLevels::default();
        rumble.record(3, &body(500, 200));
        assert_eq!(rumble.motors(4, 1), levels(0, 0));
        rumble.record(4, &triggers(7, 0));
        assert_eq!(rumble.motors(4, 1), levels(0, 7));
        rumble.clear(1);
        assert_eq!(rumble.motors(4, 1), levels(0, 0));
    }

    #[test]
    fn requests_for_impossible_slots_are_ignored() {
        let mut rumble = RumbleLevels::default();
        rumble.record(
            0,
            &NativeEvent::Rumble {
                controller_number: 16,
                low_frequency: 1,
                high_frequency: 1,
            },
        );
        assert_eq!(rumble.motors(0, 16), levels(0, 0));
    }

    #[test]
    fn every_level_survives_the_gain_scale() {
        for level in [205, 4096, 40_000, u16::MAX] {
            assert_eq!(gain(level) * f32::from(BASE_LEVEL), f32::from(level));
            assert!(gain(level) >= 0.05);
        }
    }
}
