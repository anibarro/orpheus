//! Exact per-channel statistics for a staged signed 16-bit PCM capture.

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Channel {
    pub sum: i64,
    pub square_sum: u64,
    pub min: i32,
    pub max: i32,
    pub negative_rail: u32,
    pub positive_rail: u32,
}

impl Channel {
    fn active() -> Self {
        Self { min: i32::from(i16::MAX), max: i32::from(i16::MIN), ..Self::default() }
    }

    fn sample(&mut self, value: i16) {
        let wide = i32::from(value);
        self.sum += i64::from(wide);
        self.square_sum += (wide * wide) as u64;
        self.min = self.min.min(wide);
        self.max = self.max.max(wide);
        self.negative_rail += u32::from(value == i16::MIN);
        self.positive_rail += u32::from(value == i16::MAX);
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub version: u32,
    pub frames: u32,
    pub channels: u32,
    pub reserved: u32,
    pub channel: [Channel; 2],
    pub cross_product_sum: i64,
}

/// Visit each complete interleaved frame once. Channel slots follow capture
/// order, and mono leaves the second slot and cross-product sum zero.
pub fn analyze(pcm: &[u8], channels: u32) -> Option<Stats> {
    let (first, second, cross_product_sum, frames) = match channels {
        1 => {
            let (frames, tail) = pcm.as_chunks::<2>();
            let count = frame_count(frames.len(), tail)?;
            let mut first = Channel::active();
            for &sample in frames {
                first.sample(i16::from_le_bytes(sample));
            }
            (first, Channel::default(), 0, count)
        }
        2 => {
            let (frames, tail) = pcm.as_chunks::<4>();
            let count = frame_count(frames.len(), tail)?;
            let mut first = Channel::active();
            let mut second = Channel::active();
            let mut cross_product_sum = 0i64;
            for &[a, b, c, d] in frames {
                let left = i16::from_le_bytes([a, b]);
                let right = i16::from_le_bytes([c, d]);
                first.sample(left);
                second.sample(right);
                cross_product_sum += i64::from(i32::from(left) * i32::from(right));
            }
            (first, second, cross_product_sum, count)
        }
        _ => return None,
    };
    Some(Stats { version: 1, frames, channels, reserved: 0, channel: [first, second], cross_product_sum })
}

fn frame_count(frames: usize, tail: &[u8]) -> Option<u32> {
    if frames == 0 || !tail.is_empty() {
        return None;
    }
    // With at most u32::MAX frames, the absolute sum of products is below 2^62.
    u32::try_from(frames).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captures_channel_order_asymmetry_and_both_sample_rails() {
        let pcm = [0x00, 0x80, 0x01, 0x00, 0xff, 0x7f, 0xfe, 0xff, 0x01, 0x00, 0x03, 0x00];
        let stats = analyze(&pcm, 2).unwrap();
        assert_eq!((stats.frames, stats.channels, stats.cross_product_sum), (3, 2, -98_299));
        assert_eq!(
            stats.channel,
            [
                Channel {
                    min: -32_768,
                    max: 32_767,
                    sum: 0,
                    square_sum: 2_147_418_114,
                    negative_rail: 1,
                    positive_rail: 1
                },
                Channel { min: -2, max: 3, sum: 2, square_sum: 14, negative_rail: 0, positive_rail: 0 },
            ]
        );
    }

    #[test]
    fn analyzes_positive_mono_samples_and_requires_complete_frames() {
        let stats = analyze(&[1, 0, 3, 0], 1).unwrap();
        assert_eq!((stats.frames, stats.channels, stats.cross_product_sum), (2, 1, 0));
        assert_eq!(
            stats.channel[0],
            Channel { min: 1, max: 3, sum: 4, square_sum: 10, ..Channel::default() }
        );
        assert_eq!(stats.channel[1], Channel::default());
        for (pcm, channels) in
            [(&[][..], 1), (&[1, 2, 3][..], 1), (&[1, 2, 3, 4, 5, 6][..], 2), (&[1; 8][..], 4)]
        {
            assert_eq!(analyze(pcm, channels), None);
        }
    }
}
