//! The receiving half (feature `receiver`, host only): what an infrared
//! receiver and a decoder behind it make of the samples.
//!
//! It is the check on the encoders, so it takes nothing from them: the
//! timings are the IRP notations of the JP1 Remotes wiki (hifi-remote.com
//! pages NEC1, NECx2, Sony12, RC5, RC6, Panasonic, Kaseikyo, JVC, Sharp),
//! while the encoders follow sbprojects.net where it covers the protocol;
//! bits are read here into numbers by position, not by building the
//! frame again. (Samsung and Kaseikyo are only in the first source: there
//! the independent check is the published captures in
//! `tests/protocols.rs`.)

use std::vec::Vec;

/// A mark and the space after it, µs.
pub type Pair = (u32, u32);

/// What a frame said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Frame {
    /// 32 bits after NEC's 16-unit header: the four bytes in their order.
    Nec([u8; 4]),
    /// NEC's short frame of a held key.
    NecRepeat,
    /// 32 bits after Samsung's 8-unit header.
    Samsung([u8; 4]),
    Sirc {
        bits: u8,
        device: u8,
        ext: u8,
        function: u8,
    },
    Rc5 {
        toggle: bool,
        device: u8,
        function: u8,
    },
    Rc6 {
        toggle: bool,
        device: u8,
        function: u8,
    },
    /// 48 bits after an 8/4 header of 432 µs units: the six bytes.
    Kaseikyo([u8; 6]),
    /// With or without the header of the first frame.
    Jvc {
        header: bool,
        device: u8,
        function: u8,
    },
    /// `inverted`: the second half, its function already restored.
    Sharp {
        inverted: bool,
        device: u8,
        function: u8,
    },
}

/// Within 25 % (and at least 100 µs) of `ideal`: what receiver modules
/// make of a mark or a space varies by about that.
fn near(us: u32, ideal: u32) -> bool {
    us.abs_diff(ideal) <= (ideal / 4).max(100)
}

/// Bits by the space after a mark of `t`, lowest first.
fn by_space(p: &[Pair], t: u32, zero: u32, one: u32) -> Option<u64> {
    let mut v = 0u64;
    for (i, &(m, s)) in p.iter().enumerate() {
        if !near(m, t) {
            return None;
        }
        if near(s, one) {
            v |= 1 << i;
        } else if !near(s, zero) {
            return None;
        }
    }
    Some(v)
}

/// The frame's time cut into units of `t`: `true` for each lit one. The
/// last space is the gap: dark to the frame's end.
fn units(p: &[Pair], t: u32, need: usize) -> Option<Vec<bool>> {
    let mut v = Vec::new();
    for (i, &(m, s)) in p.iter().enumerate() {
        for (us, on) in [(m, true), (s, false)] {
            if !on && i + 1 == p.len() {
                v.resize(v.len().max(need), false);
                break;
            }
            let k = (us + t / 2) / t;
            if k == 0 || us.abs_diff(k * t) > t * 3 / 8 {
                return None;
            }
            v.extend(std::iter::repeat_n(on, k as usize));
        }
    }
    (v.len() == need).then_some(v)
}

fn bytes<const N: usize>(v: u64) -> [u8; N] {
    std::array::from_fn(|i| (v >> (8 * i)) as u8)
}

/// One frame (its last space is the gap after it).
#[must_use]
pub fn decode_frame(p: &[Pair]) -> Option<Frame> {
    let &(m0, s0) = p.first()?;
    // {38.0k,564}<1,-1|1,-3>(16,-8,D:8,S:8,F:8,~F:8,1,^108m,(16,-4,1,^108m)*)
    if near(m0, 16 * 564) && near(s0, 4 * 564) && p.len() == 2 && near(p[1].0, 564) {
        return Some(Frame::NecRepeat);
    }
    if near(m0, 16 * 564) && near(s0, 8 * 564) && p.len() == 34 && near(p[33].0, 564) {
        return by_space(&p[1..33], 564, 564, 3 * 564).map(|v| Frame::Nec(bytes(v)));
    }
    // {38.4k,564}<1,-1|1,-3>(8,-8,D:8,S:8,F:8,~F:8,1,^108m)+
    if near(m0, 8 * 564) && near(s0, 8 * 564) && p.len() == 34 && near(p[33].0, 564) {
        return by_space(&p[1..33], 564, 564, 3 * 564).map(|v| Frame::Samsung(bytes(v)));
    }
    // {37k,432}<1,-1|1,-3>(8,-4,M:8,N:8,X:4,D:4,S:8,F:8,E:4,C:4,1,-173)+
    if near(m0, 8 * 432) && near(s0, 4 * 432) && p.len() == 50 && near(p[49].0, 432) {
        return by_space(&p[1..49], 432, 432, 3 * 432).map(|v| Frame::Kaseikyo(bytes(v)));
    }
    // {38k,525}<1,-1|1,-3>(16,-8,(D:8,F:8,1,-45)+)
    let jvc = |p: &[Pair], header| {
        let v = by_space(&p[..16], 525, 525, 3 * 525)?;
        near(p[16].0, 525).then_some(Frame::Jvc { header, device: v as u8, function: (v >> 8) as u8 })
    };
    if near(m0, 16 * 525) && near(s0, 8 * 525) && p.len() == 18 {
        return jvc(&p[1..], true);
    }
    if p.len() == 17 && near(m0, 525) {
        return jvc(p, false);
    }
    // {40k,600}<1,-1|2,-1>(4,-1,F:7,D:5,^45m)+; Sony15 D:8, Sony20 D:5,S:8
    if near(m0, 4 * 600) && near(s0, 600) && matches!(p.len(), 13 | 16 | 21) {
        return sirc(&p[1..]);
    }
    // {38k,264}<1,-3|1,-7>(D:5,F:8,1:2,1,-165,D:5,~F:8,2:2,1,-165)+
    if p.len() == 16
        && let Some(v) = by_space(&p[..15], 264, 3 * 264, 7 * 264)
        && near(p[15].0, 264)
    {
        let (device, f) = ((v & 31) as u8, (v >> 5) as u8);
        return match v >> 13 {
            1 => Some(Frame::Sharp { inverted: false, device, function: f }),
            2 => Some(Frame::Sharp { inverted: true, device, function: !f }),
            _ => None,
        };
    }
    if near(m0, 6 * 444) { rc6(p) } else { rc5(p) }
}

fn sirc(p: &[Pair]) -> Option<Frame> {
    let mut v = 0u32;
    for (i, &(m, s)) in p.iter().enumerate() {
        if near(m, 2 * 600) {
            v |= 1 << i;
        } else if !near(m, 600) {
            return None;
        }
        if i + 1 < p.len() && !near(s, 600) {
            return None;
        }
    }
    let bits = p.len() as u8;
    let (device, ext) = match bits {
        12 => (v >> 7 & 31, 0),
        15 => (v >> 7 & 255, 0),
        _ => (v >> 7 & 31, v >> 12 & 255),
    };
    Some(Frame::Sirc { bits, device: device as u8, ext: ext as u8, function: (v & 127) as u8 })
}

/// {36k,444,msb}<-1,1|1,-1>(6,-2,1:1,0:3,<-2,2|2,-2>(T:1),D:8,F:8,^107m)+
fn rc6(p: &[Pair]) -> Option<Frame> {
    let u = units(p, 444, 8 + 8 + 4 + 32)?;
    if !u[..6].iter().all(|&x| x) || u[6] || u[7] {
        return None;
    }
    let bit = |i: usize, w: usize| {
        let a = u[i];
        (u[i..i + w].iter().all(|&x| x == a) && u[i + w..i + 2 * w].iter().all(|&x| x != a)).then_some(a)
    };
    if [bit(8, 1)?, bit(10, 1)?, bit(12, 1)?, bit(14, 1)?] != [true, false, false, false] {
        return None;
    }
    let toggle = bit(16, 2)?;
    let mut v = 0u16;
    for i in 0..16 {
        v = v << 1 | u16::from(bit(20 + 2 * i, 1)?);
    }
    Some(Frame::Rc6 { toggle, device: (v >> 8) as u8, function: v as u8 })
}

/// {36k,msb,889}<1,-1|-1,1>(1:1,~F:1:6,T:1,D:5,F:6,^114m)+
fn rc5(p: &[Pair]) -> Option<Frame> {
    // The first half bit is dark: before the first mark.
    let mut u = units(p, 889, 27)?;
    u.insert(0, false);
    let mut v = 0u16;
    for h in u.chunks(2) {
        if h[0] == h[1] {
            return None;
        }
        v = v << 1 | u16::from(h[1]);
    }
    (v >> 13 == 1).then_some(Frame::Rc5 {
        toggle: v >> 11 & 1 == 1,
        device: (v >> 6 & 31) as u8,
        function: (v & 63) as u8 | if v >> 12 & 1 == 0 { 64 } else { 0 },
    })
}

/// A space this long ends a frame, µs: above every space within one
/// (NEC's header has 4.5 ms), below the shortest gap (SIRC-20's 6 ms).
pub const FRAME_GAP: u32 = 5500;

/// Every frame of a train of marks and spaces; `Err` holds what is not a
/// frame of a known protocol.
#[must_use]
pub fn decode(train: &[Pair]) -> Vec<Result<Frame, Vec<Pair>>> {
    let mut v = Vec::new();
    let mut at = 0;
    for i in 0..train.len() {
        if train[i].1 >= FRAME_GAP || i + 1 == train.len() {
            let f = &train[at..=i];
            v.push(decode_frame(f).ok_or_else(|| f.to_vec()));
            at = i + 1;
        }
    }
    v
}

/// The marks and spaces of a [`Signal`](crate::Signal)'s part.
#[must_use]
pub fn pairs(durs: &[u16]) -> Vec<Pair> {
    let mut v: Vec<Pair> = Vec::new();
    for c in durs.chunks(2) {
        let (m, s) = (u32::from(c[0]), c.get(1).map_or(0, |&s| u32::from(s)));
        match v.last_mut() {
            Some(l) if m == 0 => l.1 += s,
            Some(l) if l.1 == 0 => *l = (l.0 + m, s),
            _ => v.push((m, s)),
        }
    }
    v
}

/// An LED pair and a receiver module on the stereo output: light where
/// |left − right| is above a threshold; the carrier frequency is measured.
#[derive(Clone, Debug)]
pub struct Demod {
    rate: f64,
    /// |L − R| that lights an LED.
    pub threshold: i32,
    prev: [f64; 2],
    on: bool,
    /// Samples since the last lit one, in a mark.
    dark: u32,
    /// Lengths of the current mark and space, samples.
    mark: u32,
    space: u32,
    /// Sums for the frequency: x(x₋ + x₊) and x².
    sums: (f64, f64),
    /// The marks and spaces seen, µs.
    pub train: Vec<Pair>,
    /// Frames in which right was not the exact negative of left.
    pub unbalanced: u64,
}

impl Demod {
    #[must_use]
    pub fn new(rate: u32) -> Demod {
        Demod {
            rate: f64::from(rate),
            threshold: 4000,
            prev: [0.0; 2],
            on: false,
            dark: 0,
            mark: 0,
            space: 0,
            sums: (0.0, 0.0),
            train: Vec::new(),
            unbalanced: 0,
        }
    }

    fn us(&self, n: u32) -> u32 {
        (f64::from(n) * 1e6 / self.rate).round() as u32
    }

    fn end_pair(&mut self) {
        if self.mark > 0 {
            self.train.push((self.us(self.mark), self.us(self.space)));
        }
        self.mark = 0;
        self.space = 0;
    }

    /// Take stereo frames.
    pub fn push(&mut self, pcm: &[[i16; 2]]) {
        for &[l, r] in pcm {
            let (l, r) = (i32::from(l), i32::from(r));
            self.unbalanced += u64::from(l != -r);
            let x = l - r;
            // x₋ + x₊ = 2 cos(ω) x for a sine: least squares within marks.
            if self.on && self.mark > 4 && x.abs() > self.threshold {
                let [a, b] = self.prev;
                self.sums.0 += b * (a + f64::from(x));
                self.sums.1 += b * b;
            }
            self.prev = [self.prev[1], f64::from(x)];
            if x.abs() > self.threshold {
                if self.on {
                    self.mark += self.dark;
                } else {
                    self.end_pair();
                    self.on = true;
                }
                self.mark += 1;
                self.dark = 0;
            } else if self.on {
                // A sample near the tone's zero is dark within a mark.
                self.dark += 1;
                if self.dark > 2 {
                    self.on = false;
                    self.space = self.dark;
                    self.dark = 0;
                }
            } else {
                self.space = self.space.saturating_add(1);
            }
        }
    }

    /// The end: the last mark and the silence after it.
    pub fn flush(&mut self) {
        self.space += self.dark;
        self.end_pair();
        (self.on, self.dark) = (false, 0);
    }

    /// The carrier of the light seen so far, Hz: twice the tone's
    /// frequency (0 before any).
    #[must_use]
    pub fn carrier(&self) -> f64 {
        if self.sums.1 == 0.0 {
            return 0.0;
        }
        let cos = (self.sums.0 / self.sums.1 / 2.0).clamp(-1.0, 1.0);
        2.0 * cos.acos() / std::f64::consts::TAU * self.rate
    }
}
