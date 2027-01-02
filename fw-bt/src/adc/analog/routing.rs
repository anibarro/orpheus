//! ADC input register settings from the AGPTEK ATS2851 reference.

const CONTROL_BIT_24: u32 = 1 << 24;

enum GroupSelection {
    First,
    Second,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct InputControls {
    pub input_control: u32,
    pub control: u32,
}

impl InputControls {
    /// Compute the writes produced by the reference's ADC input setup.
    /// `first` and `second` are its logical source codes. Supply the
    /// starting register words for the board's stopped ADC. The reference
    /// clears both words at shutdown. Setup can retain previous routes
    /// when given the register words from an active configuration.
    pub const fn plan(mut self, first: u32, second: u32) -> Option<Self> {
        match first {
            0 | 8 => {}
            1 => self.select_group(0, GroupSelection::First),
            2 => self.select_group(8, GroupSelection::First),
            3 => self.select_group(16, GroupSelection::First),
            4 => self.select_group(0, GroupSelection::Both),
            5 => self.select_special(0, 0x80, 0x2a),
            6 => self.select_group(16, GroupSelection::Both),
            7 => self.select_special(16, 0x80, 0x2a),
            _ => return None,
        }
        match second {
            0 | 6 => {}
            1 => self.select_group(0, GroupSelection::Second),
            2 => self.select_group(8, GroupSelection::Second),
            3 => self.select_group(16, GroupSelection::Second),
            4 => self.select_group(8, GroupSelection::Both),
            5 => self.select_special(8, 0x40, 0x15),
            _ => return None,
        }
        Some(self)
    }

    const fn select_group(&mut self, shift: u32, selection: GroupSelection) {
        // The three reference helpers have the same eight-bit layout in
        // ADC_INPUT_CTL and share the control fields in ADC_CTL.
        let (input, shared) = match selection {
            GroupSelection::First => (0xc8, 0xaa),
            GroupSelection::Second => (0x38, 0x55),
            GroupSelection::Both => (0xfc, 0xea),
        };
        self.input_control = (self.input_control & !(0x0c << shift)) | (input << shift);
        self.control |= CONTROL_BIT_24 | shared;
    }

    const fn select_special(&mut self, shift: u32, clear: u32, set: u32) {
        self.input_control = (self.input_control & !(0xfc << shift)) | (0xf0 << shift);
        self.control = (self.control & !clear) | CONTROL_BIT_24 | set;
    }
}

#[cfg(test)]
mod tests {
    use super::InputControls;

    #[test]
    fn reproduces_the_reference_for_shared_and_separate_input_groups() {
        let initial = InputControls { input_control: 0, control: 0 };
        for (first, second, input_control, control) in [
            (1, 1, 0x000000f8, 0x010000ff),
            (3, 2, 0x00c83800, 0x010000ff),
            (6, 4, 0x00fcfc00, 0x010000ea),
            (8, 6, 0, 0),
        ] {
            assert_eq!(initial.plan(first, second), Some(InputControls { input_control, control }));
        }
    }

    #[test]
    fn applies_special_routes_in_first_then_second_order() {
        let initial = InputControls { input_control: 0x55aaf0f0, control: 0xaa550f0f };
        assert_eq!(
            initial.plan(7, 5),
            Some(InputControls { input_control: 0x55f2f0f0, control: 0xab550f3f })
        );
        assert_eq!(initial.plan(9, 1), None);
        assert_eq!(initial.plan(1, 7), None);
    }
}
