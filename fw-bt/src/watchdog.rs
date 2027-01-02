//! Observe or feed the watchdog under the board's existing watchdog policy.

/// Watchdog control register in the ATS2851 reference firmware.
pub const CONTROL: usize = 0xc012_001c;

const FEED: u32 = 1;
pub const CLOCK_SELECT_MASK: u32 = 0x0e;
pub const ENABLED: u32 = 1 << 4;
pub const IRQ_MODE: u32 = 1 << 5;
pub const IRQ_PENDING: u32 = 1 << 6;

/// Board-owned access to the watchdog control register.
pub trait Register {
    fn read(&mut self) -> u32;
    fn write(&mut self, value: u32);
}

/// Reload an already-running watchdog. Return false with no write if
/// disabled. Expiry pending is write-one-to-clear, so always write zero
/// to that bit. Serialize access with other watchdog control writers.
#[must_use]
pub fn feed(register: &mut impl Register) -> bool {
    let state = register.read();
    if state & ENABLED == 0 {
        return false;
    }
    register.write((state & !IRQ_PENDING) | FEED);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Model {
        control: u32,
        last_write: Option<u32>,
        expire_on_read: bool,
    }

    impl Register for Model {
        fn read(&mut self) -> u32 {
            let sampled = self.control;
            if self.expire_on_read {
                self.control |= IRQ_PENDING;
            }
            sampled
        }

        fn write(&mut self, value: u32) {
            self.last_write = Some(value);
            let pending = self.control & IRQ_PENDING & !value;
            self.control = (value & !(FEED | IRQ_PENDING)) | pending;
        }
    }

    #[test]
    fn feeds_every_running_configuration_and_preserves_pending_expiry() {
        for mode in [0, IRQ_MODE] {
            for pending in [0, IRQ_PENDING] {
                for clock in (0..=CLOCK_SELECT_MASK).step_by(2) {
                    let control = ENABLED | mode | pending | clock;
                    let mut model = Model { control, last_write: None, expire_on_read: false };
                    assert!(feed(&mut model));
                    assert_eq!(model.last_write, Some((control & !IRQ_PENDING) | FEED));
                    assert_eq!(model.control, control);
                }
            }
        }
    }

    #[test]
    fn skips_disabled_watchdog_and_leaves_expiry_latched_across_the_feed() {
        let mut model = Model { control: IRQ_PENDING, last_write: None, expire_on_read: false };
        assert!(!feed(&mut model));
        assert_eq!(model.last_write, None);

        let control = ENABLED | IRQ_MODE | (3 << 1);
        let mut model = Model { control, last_write: None, expire_on_read: true };
        assert!(feed(&mut model));
        assert_eq!(model.last_write, Some(control | FEED));
        assert_eq!(model.control, control | IRQ_PENDING);
    }
}
