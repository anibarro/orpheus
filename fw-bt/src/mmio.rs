//! Board-provided access to word-addressed peripheral registers.

/// Complete each register access before returning. The board serializes
/// access to shared read-modify-write registers with other users and IRQs.
pub trait Registers {
    fn read(&mut self, address: usize) -> u32;
    fn write(&mut self, address: usize, value: u32);
}

/// Update ordinary read/write fields and confirm their value on readback.
pub(crate) fn write_fields(registers: &mut impl Registers, address: usize, mask: u32, fields: u32) -> bool {
    let previous = registers.read(address);
    let desired = (previous & !mask) | (fields & mask);
    if previous == desired {
        return true;
    }
    registers.write(address, desired);
    registers.read(address) & mask == desired & mask
}
