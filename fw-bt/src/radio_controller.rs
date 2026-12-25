//! Controller configuration from the AGPTEK ATS2851 reference.

pub mod hci;
pub mod rom;
pub mod service;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigInput {
    /// Board-verified callback address, including the MIPS16e mode bit.
    pub receive_entry: u32,
    /// The six address bytes in display order.
    pub bd_addr: [u8; 6],
    pub acl_pool_slots: u8,
    pub test_mode: u8,
}

#[repr(C, align(4))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReferenceConfig {
    pub bytes: [u8; 36],
}

impl ReferenceConfig {
    /// Assemble the record passed by the reference `btdrv_init`. The
    /// caller supplies the address, actual ACL pool size and verified
    /// callback entry for the target controller build.
    #[must_use]
    pub fn build(input: ConfigInput) -> Option<Self> {
        let entry = input.receive_entry;
        if entry <= 1
            || entry & 3 == 2
            || input.bd_addr == [0; 6]
            || input.bd_addr == [0xff; 6]
            || input.acl_pool_slots == 0
            || input.test_mode > 1
        {
            return None;
        }

        let [a, b, c, d, e, f] = input.bd_addr;
        let mut bytes = [0; 36];
        bytes[..6].copy_from_slice(&[f, e, d, c, b, a]);
        bytes[8..12].copy_from_slice(&entry.to_le_bytes());
        bytes[12] = 100;
        bytes[16] = input.test_mode << 5;
        bytes[17] = 1;
        bytes[20] = 4;
        bytes[21] = input.acl_pool_slots;
        bytes[24] = 63;
        Some(Self { bytes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INPUT: ConfigInput = ConfigInput {
        receive_entry: 0x8123_4561,
        bd_addr: [1, 2, 3, 4, 5, 6],
        acl_pool_slots: 9,
        test_mode: 0,
    };

    #[test]
    fn packs_the_reference_layout_with_a_mips16e_callback() {
        assert_eq!(core::mem::align_of::<ReferenceConfig>(), 4);
        let config = ReferenceConfig::build(INPUT).unwrap();
        assert_eq!(
            config.bytes,
            [
                6, 5, 4, 3, 2, 1, 0, 0, 0x61, 0x45, 0x23, 0x81, 100, 0, 0, 0, 0, 1, 0, 0, 4, 9, 0, 0, 63, 0,
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ]
        );
        let config = ReferenceConfig::build(ConfigInput {
            receive_entry: 0x8123_4564,
            acl_pool_slots: 8,
            test_mode: 1,
            ..INPUT
        })
        .unwrap();
        assert_eq!(&config.bytes[8..12], &0x8123_4564u32.to_le_bytes());
        assert_eq!(config.bytes[16], 0x20);
        assert_eq!(config.bytes[21], 8);
    }

    #[test]
    fn rejects_an_invalid_entry_or_missing_board_values() {
        for input in [
            ConfigInput { receive_entry: 1, ..INPUT },
            ConfigInput { receive_entry: 0x8100_0002, ..INPUT },
            ConfigInput { bd_addr: [0; 6], ..INPUT },
            ConfigInput { bd_addr: [0xff; 6], ..INPUT },
            ConfigInput { acl_pool_slots: 0, ..INPUT },
            ConfigInput { test_mode: 2, ..INPUT },
        ] {
            assert_eq!(ReferenceConfig::build(input), None);
        }
    }
}
