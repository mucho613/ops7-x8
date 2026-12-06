use serde::{Deserialize, Serialize};
pub const SLOTS: usize = 8;
pub const DEFAULT_PLUGIN: &str = "/usr/lib/vst3/chipsynth-OPS7.vst3";
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct SlotConfig {
    pub enabled: bool,
    pub mute: bool,
    pub solo: bool,
    pub gain_db: f32,
    pub pan_trim: f32,
    pub tune_trim: f32,
}
impl Default for SlotConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mute: false,
            solo: false,
            gain_db: -18.,
            pan_trim: 0.,
            tune_trim: 0.,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RackConfig {
    pub slots: [SlotConfig; SLOTS],
    pub spread: f32,
    pub width: f32,
    pub master_db: f32,
    pub channel: u8,
}
impl Default for RackConfig {
    fn default() -> Self {
        let mut c = Self {
            slots: [SlotConfig::default(); SLOTS],
            spread: 4.,
            width: 0.5,
            master_db: -6.,
            channel: 0,
        };
        c.template(2);
        c
    }
}
impl RackConfig {
    pub fn template(&mut self, n: usize) {
        let n = n.clamp(1, 8);
        self.spread = match n {
            1 => 0.,
            2 => 4.,
            4 => 7.,
            _ => 10.,
        };
        self.width = match n {
            1 => 0.,
            2 => 0.5,
            4 => 0.7,
            _ => 0.85,
        };
        for (i, s) in self.slots.iter_mut().enumerate() {
            *s = SlotConfig {
                enabled: i < n,
                gain_db: -20. * (n as f32).log10(),
                ..Default::default()
            };
        }
    }
    pub fn position(&self, i: usize) -> f32 {
        let count = self.slots.iter().filter(|s| s.enabled).count();
        if count < 2 || !self.slots[i].enabled {
            return 0.;
        }
        let rank = self.slots[..i].iter().filter(|s| s.enabled).count();
        2. * rank as f32 / (count - 1) as f32 - 1.
    }
    pub fn tune(&self, i: usize) -> f32 {
        (self.position(i) * self.spread + self.slots[i].tune_trim).clamp(-100., 100.)
    }
    pub fn pan(&self, i: usize) -> f32 {
        (self.position(i) * self.width + self.slots[i].pan_trim).clamp(-1., 1.)
    }
    pub fn validate(&self) -> Result<(), String> {
        if !self.spread.is_finite()
            || !(0. ..=20.).contains(&self.spread)
            || !self.width.is_finite()
            || !(0. ..=1.).contains(&self.width)
            || !self.master_db.is_finite()
            || !(-60. ..=6.).contains(&self.master_db)
            || self.channel > 16
        {
            return Err("Invalid rack settings".into());
        }
        for s in self.slots {
            if !s.gain_db.is_finite()
                || !(-60. ..=6.).contains(&s.gain_db)
                || !s.pan_trim.is_finite()
                || !(-1. ..=1.).contains(&s.pan_trim)
                || !s.tune_trim.is_finite()
                || !(-50. ..=50.).contains(&s.tune_trim)
            {
                return Err("Invalid slot settings".into());
            }
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
pub struct RackFile {
    pub version: u32,
    pub plugin_path: String,
    pub config: RackConfig,
    pub states: [Option<String>; 8],
}
impl RackFile {
    pub fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!("Unsupported rack version {}", self.version));
        }
        self.config.validate()?;
        for (i, s) in self.config.slots.iter().enumerate() {
            if s.enabled && self.states[i].is_none() {
                return Err(format!("Slot {} is missing its plugin state", i + 1));
            }
        }
        Ok(())
    }
}
pub fn route(mut e: crate::bridge::MidiEvent, channel: u8) -> Option<crate::bridge::MidiEvent> {
    let status = e.bytes[0];
    if !(0x80..0xf0).contains(&status) || status & 0xf0 == 0xc0 {
        return None;
    }
    if channel != 0 && status & 15 != channel - 1 {
        return None;
    }
    e.bytes[0] = status & 0xf0;
    Some(e)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn symmetric() {
        for n in [2, 4, 8] {
            let mut c = RackConfig::default();
            c.template(n);
            assert!((0..n).map(|i| c.tune(i)).sum::<f32>().abs() < 0.0001);
            assert!((c.tune(0) + c.spread).abs() < 0.001);
            assert_eq!(c.pan(n - 1), c.width);
        }
    }
    #[test]
    fn trims_persist() {
        let mut c = RackConfig::default();
        c.slots[0].tune_trim = 2.;
        c.spread = 10.;
        assert_eq!(c.tune(0), -8.);
        c.spread = 0.;
        assert_eq!(c.tune(0), 2.);
    }
    #[test]
    fn routing() {
        use crate::bridge::MidiEvent as M;
        assert!(route(M::new(&[0xc0, 2]), 0).is_none());
        assert!(route(M::new(&[0x91, 60, 90]), 1).is_none());
        assert_eq!(route(M::new(&[0x92, 60, 90]), 0).unwrap().bytes[0], 0x90);
        assert_eq!(route(M::new(&[0xb0, 64, 127]), 0).unwrap().bytes[1], 64);
    }
    #[test]
    fn saved_rack_validation() {
        let mut f = RackFile {
            version: 1,
            plugin_path: DEFAULT_PLUGIN.into(),
            config: RackConfig::default(),
            states: std::array::from_fn(|_| None),
        };
        assert!(f.validate().is_err());
        f.states[0] = Some("a".into());
        f.states[1] = Some("b".into());
        assert!(f.validate().is_ok());
        let bytes = serde_json::to_vec(&f).unwrap();
        let copy: RackFile = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(copy.config.tune(1), f.config.tune(1));
        f.version = 2;
        assert!(f.validate().is_err());
    }
    #[test]
    fn validation() {
        let mut c = RackConfig::default();
        c.spread = f32::NAN;
        assert!(c.validate().is_err());
    }
}
