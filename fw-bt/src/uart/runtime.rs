//! Nonblocking legacy UART service for the Bluetooth module.

use super::{Registers, read_fifo, take_errors, write_fifo};
use crate::SendError;
use crate::classic::native::Transmit;
use crate::module::{HciSend, Module, Output, UartSender};

const RX_BYTES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Runtime,
    ControllerReset,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// RX bytes accepted by the module.
    pub received: usize,
    /// TX bytes queued to the hardware FIFO.
    pub sent: usize,
    /// Latched hardware status bits. UART I/O is paused while these are set.
    pub wire_errors: u32,
}

struct Outputs<'a, H> {
    sender: &'a mut UartSender,
    hci: H,
    uart_enabled: bool,
    invalid_uart: bool,
}

impl<H: FnMut(Transmit<'_>) -> HciSend> Output for Outputs<'_, H> {
    fn uart(&mut self, frame: &[u8]) -> bool {
        if !self.uart_enabled {
            return false;
        }
        match self.sender.enqueue(frame) {
            Ok(()) => true,
            Err(SendError::Busy) => false,
            Err(SendError::InvalidPacket) => {
                self.invalid_uart = true;
                false
            }
        }
    }

    fn hci(&mut self, packet: Transmit<'_>) -> bool {
        self.send_hci(packet) == HciSend::Accepted
    }

    fn send_hci(&mut self, packet: Transmit<'_>) -> HciSend {
        (self.hci)(packet)
    }
}

/// FIFO staging for one module and one configured UART. The loader owns
/// the clocks, pad mux, exclusive FIFO access and host-busy level.
pub struct UartRuntime {
    tx: UartSender,
    rx: [u8; RX_BYTES],
    next: usize,
    end: usize,
    wire_errors: u32,
    discard_rx: bool,
}

impl UartRuntime {
    #[must_use]
    pub const fn new() -> Self {
        Self { tx: UartSender::new(), rx: [0; RX_BYTES], next: 0, end: 0, wire_errors: 0, discard_rx: false }
    }

    /// Prepare for the module's controller restart. Keep a partially sent
    /// UART frame and discard staged input from the old session.
    /// Return false if a wire fault requires a fresh frame boundary.
    #[must_use]
    pub fn prepare_controller_restart(&mut self) -> bool {
        if self.wire_errors != 0 {
            return false;
        }
        self.tx.discard_unstarted();
        self.discard_input();
        true
    }

    /// When the board has established a fresh wire boundary, discard staging
    /// and clear the reported hardware fault before restarting the module.
    pub fn reset_wire(&mut self) {
        self.tx.reset();
        self.wire_errors = 0;
        self.discard_input();
    }

    fn discard_input(&mut self) {
        self.next = 0;
        self.end = 0;
        self.discard_rx = true;
    }

    fn sample_errors(&mut self, registers: &mut impl Registers) {
        self.wire_errors |= take_errors(registers);
    }

    fn flush(&mut self, registers: &mut impl Registers, host_busy: impl FnMut() -> bool) -> usize {
        if self.wire_errors != 0 {
            return 0;
        }
        let count = write_fifo(registers, self.tx.pending(), host_busy);
        let _ = self.tx.advance(count);
        count
    }

    /// Call after servicing incoming HCI. Work is bounded to one RX burst
    /// and two TX attempts. Each FIFO write samples host-busy. The core
    /// continues servicing HCI even while the UART is paused.
    pub fn poll(
        &mut self,
        module: &mut Module,
        now: u64,
        registers: &mut impl Registers,
        host_busy: impl FnMut() -> bool,
        hci: impl FnMut(Transmit<'_>) -> bool,
    ) -> Result<Report, Error> {
        self.poll_with_service_hint(module, now, registers, host_busy, hci).map(|(report, _)| report)
    }

    /// Also report whether another foreground pass can service queued
    /// work. A TX frame still staged at the end needs a UART wakeup.
    pub fn poll_with_service_hint(
        &mut self,
        module: &mut Module,
        now: u64,
        registers: &mut impl Registers,
        host_busy: impl FnMut() -> bool,
        mut hci: impl FnMut(Transmit<'_>) -> bool,
    ) -> Result<(Report, bool), Error> {
        self.poll_with_checked_hci(module, now, registers, host_busy, |packet| {
            if hci(packet) { HciSend::Accepted } else { HciSend::Busy }
        })
    }

    /// Poll with a transport that can report a fault in addition to backpressure.
    pub fn poll_with_checked_hci(
        &mut self,
        module: &mut Module,
        now: u64,
        registers: &mut impl Registers,
        mut host_busy: impl FnMut() -> bool,
        hci: impl FnMut(Transmit<'_>) -> HciSend,
    ) -> Result<(Report, bool), Error> {
        if module.radio_mut().requires_reset() {
            return Err(Error::ControllerReset);
        }
        // A player can respond as soon as the last Ready byte is sent.
        // Drain old RX first whenever the new Ready is already staged.
        let ready_queued = self.discard_rx && module.uart_ready();
        self.sample_errors(registers);
        let mut sent = if ready_queued { 0 } else { self.flush(registers, &mut host_busy) };
        self.sample_errors(registers);
        let mut receiver_clear = !self.discard_rx;
        let mut rx_limit_hit = false;
        if self.wire_errors == 0 && self.next == self.end {
            self.next = 0;
            self.end = read_fifo(registers, &mut self.rx);
            rx_limit_hit = self.end == RX_BYTES;
            if self.discard_rx {
                // A full read may have left old bytes in hardware. Hold
                // Ready until a later read reaches an empty FIFO.
                receiver_clear = !rx_limit_hit;
                self.end = 0;
            }
            self.sample_errors(registers);
        }

        let uart_enabled = self.wire_errors == 0 && receiver_clear;
        let mut output = Outputs { sender: &mut self.tx, hci, uart_enabled, invalid_uart: false };
        let received = if uart_enabled && self.next != self.end {
            module
                .receive_uart(now, &self.rx[self.next..self.end], &mut output)
                .map_err(|_| Error::Runtime)?
        } else {
            0
        };
        self.next += received;
        module.poll(now, &mut output).map_err(|_| Error::Runtime)?;
        if module.radio_mut().requires_reset() {
            return Err(Error::ControllerReset);
        }
        if output.invalid_uart {
            return Err(Error::Runtime);
        }
        self.sample_errors(registers);
        if !ready_queued || receiver_clear {
            sent += self.flush(registers, host_busy);
        }
        self.sample_errors(registers);
        // Keep dropping old RX through controller startup and until the
        // new Ready frame has reached the hardware FIFO.
        let tx_clear = self.wire_errors == 0 && self.tx.pending().is_empty();
        let ready_sent = self.discard_rx && tx_clear && uart_enabled && module.uart_ready();
        if ready_sent {
            self.discard_rx = false;
        }
        // A full stale slice needs another drain even with Ready still
        // staged. After sending Ready, make a fresh pass for the reply.
        let pending = ready_sent
            || (rx_limit_hit && self.wire_errors == 0 && (tx_clear || self.discard_rx))
            || module.has_profile_work()
            || (tx_clear && uart_enabled && (self.next != self.end || module.has_uart_work()));
        Ok((Report { sent, received, wire_errors: self.wire_errors }, pending))
    }
}

impl Default for UartRuntime {
    fn default() -> Self {
        Self::new()
    }
}
