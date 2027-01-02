//! Shared serial probe for the host replay and the ATS2851 RAM entry point.
#![no_std]
#![forbid(unsafe_code)]

use orpheus_bt::responder::{Identity, Responder, UnavailableRadio};

pub mod a2dp;
pub mod adc;
pub mod avdtp;
pub mod avrcp;
pub mod classic;
pub mod irq;
pub mod mmio;
pub mod module;
pub mod nor;
pub mod radio_clock;
pub mod radio_controller;
pub mod timer;
mod tx;
pub mod uart;
pub mod watchdog;
pub use tx::{ByteSender, SendError, WriteError};

/// Diagnostic build code returned by the stock-style version command.
pub const PROTOTYPE_IDENTITY: Identity = Identity { build: 0x8000_0001, baud_index: 6, tx_power: 7 };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Transport,
    InvalidTransferLength,
}

/// Blocking byte I/O supplied by a replay process or the RAM probe caller.
/// Read returns zero when the input stream has ended. Transfers may be short.
pub trait Serial {
    fn read(&mut self, bytes: &mut [u8]) -> Result<usize, Error>;
    fn write(&mut self, bytes: &[u8]) -> Result<usize, Error>;
}

/// Complete a write across short transfers.
pub fn write_all(port: &mut impl Serial, mut bytes: &[u8]) -> Result<(), Error> {
    while !bytes.is_empty() {
        let n = port.write(bytes)?;
        if n == 0 {
            return Err(Error::InvalidTransferLength);
        }
        bytes = bytes.get(n..).ok_or(Error::InvalidTransferLength)?;
    }
    Ok(())
}

/// Start the serial responder and process input until EOF or an I/O error.
pub fn serve(port: &mut impl Serial) -> Result<(), Error> {
    let mut module = Responder::new(PROTOTYPE_IDENTITY, UnavailableRadio);
    let mut status = Ok(());
    module.ready(&mut |frame| status = write_all(port, frame));
    status?;

    let mut input = [0; 64];
    loop {
        let n = port.read(&mut input)?;
        if n == 0 {
            return Ok(());
        }
        for byte in input.get(..n).ok_or(Error::InvalidTransferLength)? {
            module.receive(core::slice::from_ref(byte), &mut |frame| {
                if status.is_ok() {
                    status = write_all(port, frame);
                }
            });
            status?;
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use self::std::vec::Vec;
    use super::{Error, Serial, serve};

    #[test]
    fn short_transfers_preserve_frame_boundaries() {
        struct Port<'a> {
            input: &'a [u8],
            output: Vec<u8>,
        }

        impl Serial for Port<'_> {
            fn read(&mut self, bytes: &mut [u8]) -> Result<usize, Error> {
                let Some((&byte, rest)) = self.input.split_first() else { return Ok(0) };
                bytes[0] = byte;
                self.input = rest;
                Ok(1)
            }

            fn write(&mut self, bytes: &[u8]) -> Result<usize, Error> {
                self.output.push(bytes[0]);
                Ok(1)
            }
        }

        let mut port = Port { input: &[0xaa, 0, 1, 0x24, 0xdb], output: Vec::new() };
        assert_eq!(serve(&mut port), Ok(()));
        assert_eq!(
            port.output,
            [
                0xaa, 0, 1, 0x23, 0xdc, // Ready
                0xaa, 0, 2, 0, 0x24, 0xda, // Acknowledgment
                0xaa, 0, 2, 0x29, 1, 0xd4, // Cancel connection
                0xaa, 0, 1, 0x24, 0xdb, // Shutdown complete
            ]
        );
    }

    #[test]
    fn invalid_or_failed_write_ends_the_session() {
        struct Port(Result<usize, Error>);

        impl Serial for Port {
            fn read(&mut self, _: &mut [u8]) -> Result<usize, Error> {
                panic!("read after the ready write failed");
            }

            fn write(&mut self, _: &[u8]) -> Result<usize, Error> {
                self.0
            }
        }

        for (result, expected) in [
            (Ok(0), Error::InvalidTransferLength),
            (Ok(6), Error::InvalidTransferLength),
            (Err(Error::Transport), Error::Transport),
        ] {
            assert_eq!(serve(&mut Port(result)), Err(expected));
        }
    }
}
