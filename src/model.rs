//! Project data and keyframe maths.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Ease {
    Linear,
    In,
    Out,
    InOut,
    Back,
    Bounce,
    Hold,
}

impl Ease {
    pub const ALL: [Ease; 7] = [Ease::Linear, Ease::In, Ease::Out, Ease::InOut, Ease::Back, Ease::Bounce, Ease::Hold];

    pub fn name(self) -> &'static str {
        match self {
            Ease::Linear => "Linear",
            Ease::In => "Ease in",
            Ease::Out => "Ease out",
            Ease::InOut => "Ease in-out",
            Ease::Back => "Back",
            Ease::Bounce => "Bounce",
            Ease::Hold => "Hold",
        }
    }

    pub fn apply(self, u: f64) -> f64 {
        match self {
            Ease::Linear => u,
            Ease::In => u * u * u,
            Ease::Out => 1.0 - (1.0 - u).powi(3),
            Ease::InOut if u < 0.5 => 4.0 * u * u * u,
            Ease::InOut => 1.0 - (-2.0 * u + 2.0).powi(3) / 2.0,
            Ease::Back => 1.0 + 2.70158 * (u - 1.0).powi(3) + 1.70158 * (u - 1.0).powi(2),
            Ease::Bounce => {
                let (n, d) = (7.5625, 2.75);
                if u < 1.0 / d {
                    n * u * u
                } else if u < 2.0 / d {
                    let v = u - 1.5 / d;
                    n * v * v + 0.75
                } else if u < 2.5 / d {
                    let v = u - 2.25 / d;
                    n * v * v + 0.9375
                } else {
                    let v = u - 2.625 / d;
                    n * v * v + 0.984375
                }
            }
            Ease::Hold => 0.0,
        }
    }
}

/// Time is measured from the start of the layer. The easing shapes the segment after the key.
#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Key {
    pub t: f64,
    pub v: f64,
    pub ease: Ease,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Prop {
    pub base: f64,
    pub keys: Vec<Key>,
}

impl Prop {
    pub fn value(&self, t: f64) -> f64 {
        let Some(first) = self.keys.first() else { return self.base };
        if t <= first.t {
            return first.v;
        }
        for pair in self.keys.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if t < b.t {
                return a.v + (b.v - a.v) * a.ease.apply((t - a.t) / (b.t - a.t));
            }
        }
        self.keys[self.keys.len() - 1].v
    }

    pub fn key_at(&self, t: f64) -> Option<usize> {
        self.keys.iter().position(|k| (k.t - t).abs() < 0.02)
    }

    fn insert(&mut self, key: Key) {
        self.keys.push(key);
        self.keys.sort_by(|a, b| a.t.total_cmp(&b.t));
    }

    pub fn set(&mut self, t: f64, v: f64) {
        if self.keys.is_empty() {
            self.base = v;
        } else if let Some(i) = self.key_at(t) {
            self.keys[i].v = v;
        } else {
            self.insert(Key { t, v, ease: Ease::InOut });
        }
    }

    pub fn toggle(&mut self, t: f64) {
        if let Some(i) = self.key_at(t) {
            let old = self.keys.remove(i);
            if self.keys.is_empty() {
                self.base = old.v;
            }
        } else {
            let v = self.value(t);
            self.insert(Key { t, v, ease: Ease::InOut });
        }
    }

    fn split(&mut self, cut: f64) -> Prop {
        if self.keys.is_empty() {
            return self.clone();
        }
        let v = self.value(cut);
        let ease = self.keys.iter().rev().find(|k| k.t < cut).map_or(Ease::Linear, |k| k.ease);
        let mut right = vec![Key { t: 0.0, v, ease }];
        right.extend(self.keys.iter().filter(|k| k.t > cut).map(|k| Key { t: k.t - cut, ..*k }));
        self.keys.retain(|k| k.t < cut);
        self.keys.push(Key { t: cut, v, ease });
        Prop { base: self.base, keys: right }
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub enum Kind {
    Video,
    Image,
    Audio,
    Text,
    Shape,
}

pub const X: usize = 0;
pub const Y: usize = 1;
pub const SCALE: usize = 2;
pub const ROTATION: usize = 3;
pub const OPACITY: usize = 4;
pub const PROP_NAMES: [&str; 5] = ["X", "Y", "Scale %", "Rotation", "Opacity %"];

#[derive(Clone, Serialize, Deserialize)]
pub struct Layer {
    pub id: u64,
    pub name: String,
    pub kind: Kind,
    pub start: f64,
    pub len: f64,
    pub trim: f64,
    pub volume: f64,
    /// File name inside the project folder.
    pub media: String,
    pub width: u32,
    pub height: u32,
    pub source_len: f64,
    pub has_audio: bool,
    pub preview_fps: f64,
    pub text: String,
    pub font_size: f32,
    pub color: [u8; 3],
    pub ellipse: bool,
    pub props: [Prop; 5],
}

impl Layer {
    pub fn new(id: u64, name: &str, kind: Kind, start: f64) -> Layer {
        let base = |base| Prop { base, keys: Vec::new() };
        Layer {
            id,
            name: name.to_string(),
            kind,
            start,
            len: 5.0,
            trim: 0.0,
            volume: 1.0,
            media: String::new(),
            width: 400,
            height: 300,
            source_len: 0.0,
            has_audio: false,
            preview_fps: 30.0,
            text: "Your title".to_string(),
            font_size: 120.0,
            color: [255, 255, 255],
            ellipse: false,
            props: [base(0.0), base(0.0), base(100.0), base(0.0), base(100.0)],
        }
    }

    pub fn active(&self, t: f64) -> bool {
        t >= self.start && t < self.start + self.len
    }

    pub fn value(&self, prop: usize, t: f64) -> f64 {
        self.props[prop].value(t - self.start)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub next_id: u64,
    pub layers: Vec<Layer>,
}

impl Project {
    pub fn duration(&self) -> f64 {
        self.layers.iter().map(|l| l.start + l.len).fold(0.0, f64::max)
    }

    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Cuts a layer in two at timeline position `t`. Returns the id of the right-hand piece.
    pub fn split(&mut self, id: u64, t: f64) -> Option<u64> {
        let i = self.layers.iter().position(|l| l.id == id)?;
        let cut = t - self.layers[i].start;
        if cut <= 0.02 || cut >= self.layers[i].len - 0.02 {
            return None;
        }
        let new_id = self.new_id();
        let left = &mut self.layers[i];
        let mut right = left.clone();
        right.id = new_id;
        right.start = t;
        right.len = left.len - cut;
        if matches!(left.kind, Kind::Video | Kind::Audio) {
            right.trim += cut;
        }
        for (l, r) in left.props.iter_mut().zip(right.props.iter_mut()) {
            *r = l.split(cut);
        }
        left.len = cut;
        self.layers.insert(i + 1, right);
        Some(new_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_interpolate_and_split() {
        let mut p = Project { name: "t".into(), width: 100, height: 100, fps: 30, next_id: 1, layers: vec![Layer::new(1, "a", Kind::Video, 0.0)] };
        p.layers[0].props[X].keys = vec![Key { t: 0.0, v: 0.0, ease: Ease::Linear }, Key { t: 4.0, v: 100.0, ease: Ease::Linear }];
        assert_eq!(p.layers[0].value(X, 1.0), 25.0);
        let right = p.split(1, 2.0).unwrap();
        assert_eq!(p.layers[1].id, right);
        assert_eq!((p.layers[1].trim, p.layers[0].len), (2.0, 2.0));
        assert_eq!(p.layers[1].value(X, 3.0), 75.0);
    }
}
