use ats2851_prototype::classic::native::bond_store::{BODY_LEN, Bank, Flash, MARKER_LEN};

pub const BANK_BYTES: usize = BODY_LEN + MARKER_LEN;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    PowerLoss,
    NotErased,
}

#[derive(Clone)]
pub struct Model {
    pub banks: [[u8; BANK_BYTES]; 2],
    pub cut_after: Option<usize>,
    pub report_success_after_cut: bool,
    pub bytes_written: usize,
}

impl Model {
    pub const fn new() -> Self {
        Self {
            banks: [[0xff; BANK_BYTES]; 2],
            cut_after: None,
            report_success_after_cut: false,
            bytes_written: 0,
        }
    }

    fn mutate(&mut self, bank: Bank, offset: usize, bytes: &[u8], erase: bool) -> Result<(), Fault> {
        let count = self.cut_after.unwrap_or(bytes.len()).min(bytes.len());
        let dst = &mut self.banks[bank as usize][offset..offset + count];
        for (old, &new) in dst.iter_mut().zip(bytes) {
            if !erase && *old & new != new {
                return Err(Fault::NotErased);
            }
            *old = new;
        }
        self.bytes_written += count;
        if let Some(remaining) = &mut self.cut_after {
            *remaining -= count;
            if *remaining == 0 && !self.report_success_after_cut {
                return Err(Fault::PowerLoss);
            }
        }
        Ok(())
    }
}

impl Flash for Model {
    type Error = Fault;

    fn read(
        &mut self,
        bank: Bank,
        body: &mut [u8; BODY_LEN],
        marker: &mut [u8; MARKER_LEN],
    ) -> Result<(), Fault> {
        let (stored_body, stored_marker) = self.banks[bank as usize].split_at(BODY_LEN);
        body.copy_from_slice(stored_body);
        marker.copy_from_slice(stored_marker);
        Ok(())
    }

    fn erase(&mut self, bank: Bank) -> Result<(), Fault> {
        self.mutate(bank, 0, &[0xff; BANK_BYTES], true)
    }

    fn write_body(&mut self, bank: Bank, body: &[u8; BODY_LEN]) -> Result<(), Fault> {
        self.mutate(bank, 0, body, false)
    }

    fn write_marker(&mut self, bank: Bank, marker: &[u8; MARKER_LEN]) -> Result<(), Fault> {
        self.mutate(bank, BODY_LEN, marker, false)
    }
}
