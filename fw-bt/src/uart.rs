//! Polled ATS2851 UART FIFO operations from the AGPTEK reference image.
//! Board code owns the clocks, pad mux, and volatile register access.

use crate::{Error, Serial, serve};

pub mod runtime;

pub const UART0_BASE: usize = 0xc01a_0000;
pub const UART1_BASE: usize = 0xc01b_0000;

const CLOCK_HZ: u32 = 24_000_000;
const CONTROL_8N1: u32 = 0xf000_8003;
const ERROR_FLAGS: u32 = 0x00c0_001c;
const RX_EMPTY: u32 = 1 << 5;
const TX_FULL: u32 = 1 << 6;

/// Byte offsets of aligned 32-bit registers from the UART base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Register {
    Control = 0x00,
    Receive = 0x04,
    Transmit = 0x08,
    Status = 0x0c,
    Baud = 0x10,
}

/// One configured register window with exclusive FIFO ownership.
pub trait Registers {
    fn read(&mut self, register: Register) -> u32;
    fn write(&mut self, register: Register, value: u32);
}

/// Round the 24 MHz divider to the nearest integer and use it for RX and TX.
/// Requires a rate at most 24 MHz and a nonzero 16-bit divider.
#[must_use]
pub const fn baud_register(baud: u32) -> Option<u32> {
    if baud == 0 || baud > CLOCK_HZ {
        return None;
    }
    let divisor = (CLOCK_HZ + baud / 2) / baud;
    if divisor > u16::MAX as u32 {
        return None;
    }
    Some((divisor << 16) | divisor)
}

/// Apply the reference's initial 8N1 register values to a quiescent UART
/// with the 24 MHz clock running. An invalid divisor leaves it untouched.
#[must_use]
pub fn configure_8n1(registers: &mut impl Registers, baud: u32) -> bool {
    let Some(divisor) = baud_register(baud) else { return false };
    registers.write(Register::Control, CONTROL_8N1);
    registers.write(Register::Baud, divisor);
    registers.write(Register::Status, ERROR_FLAGS);
    true
}

/// Drain up to the caller's buffer length without waiting for RX.
#[must_use]
pub fn read_fifo(registers: &mut impl Registers, output: &mut [u8]) -> usize {
    let mut count = 0;
    for byte in output {
        if registers.read(Register::Status) & RX_EMPTY != 0 {
            break;
        }
        *byte = registers.read(Register::Receive) as u8;
        count += 1;
    }
    count
}

/// Return the bytes handed to the TX FIFO. The caller retains any suffix.
/// Evaluate `host_busy` before each FIFO write. Bytes already queued remain
/// in the UART. A board that handles flow control separately or has no
/// busy signal can pass a callback that returns `false`.
#[must_use]
pub fn write_fifo(registers: &mut impl Registers, data: &[u8], mut host_busy: impl FnMut() -> bool) -> usize {
    let mut count = 0;
    for &byte in data {
        if registers.read(Register::Status) & TX_FULL != 0 || host_busy() {
            break;
        }
        registers.write(Register::Transmit, u32::from(byte));
        count += 1;
    }
    count
}

/// Report the reference UART error flags and acknowledge only those flags.
#[must_use]
pub fn take_errors(registers: &mut impl Registers) -> u32 {
    let errors = registers.read(Register::Status) & ERROR_FLAGS;
    if errors != 0 {
        registers.write(Register::Status, errors);
    }
    errors
}

/// Run the serial RAM probe on an already configured UART. `poll` returns
/// the active-high host-busy level or `None` to stop. It runs on idle reads
/// and blocked writes so the caller can enforce a deadline in either case.
/// A stop during TX or a UART error reports `Error::Transport`.
pub fn run_probe(registers: &mut impl Registers, poll: impl FnMut() -> Option<bool>) -> Result<(), Error> {
    serve(&mut ProbePort { registers, poll })
}

struct ProbePort<'a, R, P> {
    registers: &'a mut R,
    poll: P,
}

impl<R: Registers, P: FnMut() -> Option<bool>> Serial for ProbePort<'_, R, P> {
    fn read(&mut self, output: &mut [u8]) -> Result<usize, Error> {
        while !output.is_empty() && (self.poll)().is_some() {
            if take_errors(self.registers) != 0 {
                return Err(Error::Transport);
            }
            let count = read_fifo(self.registers, output);
            if count != 0 {
                return Ok(count);
            }
            core::hint::spin_loop();
        }
        Ok(0)
    }

    fn write(&mut self, data: &[u8]) -> Result<usize, Error> {
        let Some(byte) = data.first() else { return Ok(0) };
        while let Some(host_busy) = (self.poll)() {
            if take_errors(self.registers) != 0 {
                return Err(Error::Transport);
            }
            let count = write_fifo(self.registers, core::slice::from_ref(byte), || host_busy);
            if count != 0 {
                return Ok(count);
            }
            core::hint::spin_loop();
        }
        Err(Error::Transport)
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use core::{cell::RefCell, convert::Infallible};
    use std::{collections::VecDeque, vec::Vec};

    use super::runtime::{Report, UartRuntime};
    use super::*;
    use crate::avdtp::{Endpoint, Seid};
    use crate::classic::native::{Receive, Transmit};
    use crate::classic::transport::RtpSeed;
    use crate::module::{Module, UartSender};

    const SEED: RtpSeed = RtpSeed { sequence: 7, timestamp: 100, ssrc: 0x0102_0304 };
    const READY: &[u8] = &[0xaa, 0, 1, 0x23, 0xdc];
    const QUERY: &[u8] = &[0xaa, 0, 2, 6, 2, 0xf6];
    const ACK: &[u8] = &[0xaa, 0, 2, 0, 6, 0xf8];
    const IDENTITY: &[u8] = b"\xaa\x00\x09\x06ATS2851\x00\x39";

    #[derive(Default)]
    struct Fifo {
        rx: VecDeque<u8>,
        tx_slots: usize,
        status: u32,
        writes: Vec<(Register, u32)>,
        reply_after_tx: Option<usize>,
    }

    impl Registers for Fifo {
        fn read(&mut self, register: Register) -> u32 {
            match register {
                Register::Receive => self.rx.pop_front().unwrap().into(),
                Register::Status => {
                    self.status
                        | if self.rx.is_empty() { RX_EMPTY } else { 0 }
                        | if self.tx_slots == 0 { TX_FULL } else { 0 }
                }
                _ => panic!("unexpected read"),
            }
        }

        fn write(&mut self, register: Register, value: u32) {
            if register == Register::Transmit {
                self.tx_slots -= 1;
            }
            if register == Register::Status {
                self.status &= !value;
            }
            self.writes.push((register, value));
            if register == Register::Transmit && self.reply_after_tx == Some(self.writes.len()) {
                self.rx.extend(QUERY);
                self.reply_after_tx = None;
            }
        }
    }

    impl Fifo {
        fn transmitted(&self) -> Vec<u8> {
            self.writes
                .iter()
                .filter_map(|&(register, value)| (register == Register::Transmit).then_some(value as u8))
                .collect()
        }
    }

    fn bluetooth_module() -> Module {
        let endpoint = Endpoint {
            seid: Seid::new(1).unwrap(),
            sample_rate: 44_100,
            channels: 2,
            preferred_bitpool: 53,
            media_mtu: 672,
            timeout_ms: 3_000,
        };
        Module::new(endpoint, 48, SEED).unwrap()
    }

    fn controller_ready(runtime: &mut UartRuntime, module: &mut Module, fifo: &mut Fifo) {
        for (opcode, event) in [
            (0x0c03u16, &[0x0e, 4, 1, 3, 0x0c, 0][..]),
            (0x1003, &[0x0e, 12, 1, 3, 0x10, 0, 4, 0, 0, 0, 0, 0, 8, 0]),
            (0x1009, &[0x0e, 10, 1, 9, 0x10, 0, 1, 2, 3, 4, 5, 6]),
            (0x0c01, &[0x0e, 4, 1, 1, 0x0c, 0]),
            (0x0c56, &[0x0e, 4, 1, 0x56, 0x0c, 0]),
            (0x1005, &[0x0e, 11, 1, 5, 0x10, 0, 64, 0, 0, 2, 0, 0, 0]),
        ] {
            let mut commands = 0;
            runtime
                .poll(
                    module,
                    1,
                    fifo,
                    || true,
                    |packet| {
                        let Transmit::Command(bytes) = packet else { panic!("expected a command") };
                        assert_eq!(&bytes[..2], &opcode.to_le_bytes());
                        commands += 1;
                        true
                    },
                )
                .unwrap();
            assert_eq!(commands, 1);
            module.receive_hci(1, Receive::Event(event)).unwrap();
        }
    }

    fn uart_tick(runtime: &mut UartRuntime, module: &mut Module, fifo: &mut Fifo) -> Report {
        runtime.poll(module, 1, fifo, || false, |_| panic!("unexpected HCI output")).unwrap()
    }

    #[test]
    fn runtime_preserves_rx_and_complete_responses_through_fifo_backpressure() {
        let mut runtime = UartRuntime::new();
        let mut module = bluetooth_module();
        let mut fifo = Fifo { tx_slots: 255, ..Fifo::default() };
        controller_ready(&mut runtime, &mut module, &mut fifo);
        let mut busy_checks = 0;
        let ready = runtime
            .poll(
                &mut module,
                1,
                &mut fifo,
                || {
                    busy_checks += 1;
                    busy_checks > 2
                },
                |_| panic!("unexpected HCI output"),
            )
            .unwrap();
        assert_eq!(ready.sent, 2);
        assert_eq!(fifo.transmitted(), &READY[..2]);

        for _ in 0..3 {
            fifo.rx.extend(QUERY);
        }
        fifo.tx_slots = 0;
        let blocked = uart_tick(&mut runtime, &mut module, &mut fifo);
        assert_eq!(blocked.sent, 0);
        assert_eq!(blocked.received, QUERY.len());
        assert!(fifo.rx.is_empty());
        let mut received = blocked.received;
        for _ in 0..64 {
            fifo.tx_slots = 1;
            let report = uart_tick(&mut runtime, &mut module, &mut fifo);
            assert!(report.sent <= 1);
            received += report.received;
        }
        assert_eq!(received, 3 * QUERY.len());
        assert_eq!(fifo.transmitted(), [READY, ACK, IDENTITY, ACK, IDENTITY, ACK, IDENTITY].concat());
    }

    /// 2026-11-29. Consuming a full slice of stale input could leave
    /// recovery waiting for a wakeup before it could send the new Ready.
    #[test]
    fn regress_uart_restart_reschedules_after_full_rx_slice() {
        let mut runtime = UartRuntime::new();
        let mut module = bluetooth_module();
        let mut fifo = Fifo { tx_slots: 255, ..Fifo::default() };
        controller_ready(&mut runtime, &mut module, &mut fifo);
        assert_eq!(uart_tick(&mut runtime, &mut module, &mut fifo).sent, READY.len());
        fifo.tx_slots = 3;
        fifo.rx.extend(QUERY);
        assert_eq!(uart_tick(&mut runtime, &mut module, &mut fifo).sent, 3);

        assert!(runtime.prepare_controller_restart());
        module.restart_after_controller_reset(1, SEED);
        controller_ready(&mut runtime, &mut module, &mut fifo);
        fifo.rx.extend([0; 64]);
        fifo.rx.extend(QUERY);
        fifo.tx_slots = 255;
        let (first, pending) = runtime
            .poll_with_service_hint(&mut module, 1, &mut fifo, || false, |_| panic!("unexpected HCI"))
            .unwrap();
        assert_eq!((first.sent, first.received, pending), (3, 0, true));
        assert_eq!(fifo.transmitted(), [READY, ACK].concat());
        let (second, pending) = runtime
            .poll_with_service_hint(&mut module, 1, &mut fifo, || false, |_| panic!("unexpected HCI"))
            .unwrap();
        assert_eq!((second.sent, second.received, pending), (READY.len(), 0, true));
        assert_eq!(fifo.transmitted(), [READY, ACK, READY].concat());

        fifo.rx.extend(QUERY);
        uart_tick(&mut runtime, &mut module, &mut fifo);
        uart_tick(&mut runtime, &mut module, &mut fifo);
        assert_eq!(fifo.transmitted(), [READY, ACK, READY, ACK, IDENTITY].concat());
    }

    /// 2026-11-29. Finishing a staged Ready before draining old RX also
    /// discarded the player's immediate response to the completed frame.
    #[test]
    fn regress_uart_restart_preserves_immediate_reply_to_ready() {
        let mut runtime = UartRuntime::new();
        let mut module = bluetooth_module();
        let mut fifo = Fifo { reply_after_tx: Some(READY.len()), ..Fifo::default() };
        assert!(runtime.prepare_controller_restart());
        module.restart_after_controller_reset(1, SEED);
        controller_ready(&mut runtime, &mut module, &mut fifo);
        fifo.tx_slots = 2;
        assert_eq!(uart_tick(&mut runtime, &mut module, &mut fifo).sent, 2);
        assert_eq!(fifo.transmitted(), &READY[..2]);

        fifo.rx.extend([0; 64]);
        fifo.rx.extend(QUERY); // This command arrived before the new Ready.
        fifo.tx_slots = 255;
        let (report, pending) = runtime
            .poll_with_service_hint(&mut module, 1, &mut fifo, || false, |_| panic!("unexpected HCI"))
            .unwrap();
        assert_eq!((report.sent, report.received, pending), (0, 0, true));
        assert_eq!(fifo.transmitted(), &READY[..2]);

        let (report, pending) = runtime
            .poll_with_service_hint(&mut module, 1, &mut fifo, || false, |_| panic!("unexpected HCI"))
            .unwrap();
        assert_eq!((report.sent, report.received, pending), (READY.len() - 2, 0, true));
        assert_eq!(fifo.transmitted(), READY);
        assert_eq!(fifo.rx.len(), QUERY.len());

        assert_eq!(uart_tick(&mut runtime, &mut module, &mut fifo).received, QUERY.len());
        uart_tick(&mut runtime, &mut module, &mut fifo);
        assert_eq!(fifo.transmitted(), [READY, ACK, IDENTITY].concat());
    }

    /// 2026-11-29. A queued player reply prevented the module from
    /// servicing profile events even when there was room to stage them.
    #[test]
    fn regress_profile_events_continue_with_player_uart_blocked() {
        const INQUIRY: &[u8] = &[0xaa, 0, 4, 0, 0x0f, 0x0c, 3, 0xde];
        const INQUIRY_ACK: &[u8] = &[0xaa, 0, 2, 0, 0, 0xfe];
        const INQUIRY_DONE: &[u8] = &[0xaa, 0, 1, 4, 0xfb];
        let mut runtime = UartRuntime::new();
        let mut module = bluetooth_module();
        let mut fifo = Fifo { tx_slots: 255, ..Fifo::default() };
        controller_ready(&mut runtime, &mut module, &mut fifo);
        assert_eq!(uart_tick(&mut runtime, &mut module, &mut fifo).sent, READY.len());
        fifo.rx.extend(INQUIRY);
        let mut sent_inquiry = false;
        runtime
            .poll(
                &mut module,
                1,
                &mut fifo,
                || false,
                |packet| {
                    assert!(matches!(packet, Transmit::Command(bytes) if bytes[..2] == [1, 4]));
                    sent_inquiry = true;
                    true
                },
            )
            .unwrap();
        assert!(sent_inquiry);

        fifo.tx_slots = 0;
        fifo.rx.extend(QUERY);
        assert_eq!(uart_tick(&mut runtime, &mut module, &mut fifo).received, QUERY.len());
        module.receive_hci(1, Receive::Event(&[0x0f, 4, 0, 1, 1, 4])).unwrap();
        let mut results = Vec::from([2, 9 * 14 + 1, 9]);
        for id in 1..=9 {
            results.extend_from_slice(&[id, 0, 2, 3, 4, 5, 1, 0, 0, 0x24, 4, 0x14, 0, 0]);
        }
        module.receive_hci(1, Receive::Event(&results)).unwrap();
        module.receive_hci(1, Receive::Event(&[1, 1, 0])).unwrap();
        assert!(module.radio_mut().has_pending_events());
        let (report, pending) = runtime
            .poll_with_service_hint(&mut module, 1, &mut fifo, || false, |_| panic!("unexpected HCI"))
            .unwrap();
        assert_eq!(report.sent, 0);
        assert!(pending, "queued profile events can progress while TX is stalled");
        assert_eq!(uart_tick(&mut runtime, &mut module, &mut fifo).sent, 0);
        assert!(!module.radio_mut().has_pending_events());

        fifo.tx_slots = 255;
        for _ in 0..12 {
            uart_tick(&mut runtime, &mut module, &mut fifo);
        }
        let sent = fifo.transmitted();
        let first = [READY, INQUIRY_ACK, ACK, IDENTITY].concat();
        assert!(sent.starts_with(&first));
        assert!(sent.ends_with(INQUIRY_DONE));
        let mut ids = Vec::new();
        let results = &sent[first.len()..sent.len() - INQUIRY_DONE.len()];
        orpheus_bt::frame::Decoder::new().feed(results, |frame| ids.push((frame.id, frame.params()[0])));
        assert_eq!(ids, (1..=9).map(|id| (3, id)).collect::<Vec<_>>());
    }

    /// 2026-11-29. A full slice of noise could consume the wakeup and
    /// leave a valid command unread in the UART FIFO during normal use.
    #[test]
    fn regress_uart_reschedules_unread_fifo_after_full_rx_slice() {
        let mut runtime = UartRuntime::new();
        let mut module = bluetooth_module();
        let mut fifo = Fifo { tx_slots: 255, ..Fifo::default() };
        controller_ready(&mut runtime, &mut module, &mut fifo);
        assert_eq!(uart_tick(&mut runtime, &mut module, &mut fifo).sent, READY.len());
        fifo.rx.extend([0; 64]);
        fifo.rx.extend(QUERY);

        let (report, pending) = runtime
            .poll_with_service_hint(&mut module, 1, &mut fifo, || false, |_| panic!("unexpected HCI"))
            .unwrap();
        assert_eq!((report.received, pending), (64, true));
        assert_eq!(fifo.rx.len(), QUERY.len());
        assert_eq!(uart_tick(&mut runtime, &mut module, &mut fifo).received, QUERY.len());
        uart_tick(&mut runtime, &mut module, &mut fifo);
        assert_eq!(fifo.transmitted(), [READY, ACK, IDENTITY].concat());
    }

    /// 2026-11-30. A restart could preserve a latched UART fault and go
    /// ahead even though the runtime could never send the new Ready.
    #[test]
    fn regress_uart_wire_fault_requires_fresh_restart_boundary() {
        let mut runtime = UartRuntime::new();
        let mut module = bluetooth_module();
        let mut fifo = Fifo { tx_slots: 255, status: 0x0040_0000, ..Fifo::default() };
        fifo.rx.extend(QUERY);
        controller_ready(&mut runtime, &mut module, &mut fifo);
        let report = uart_tick(&mut runtime, &mut module, &mut fifo);
        assert_eq!(report, Report { wire_errors: 0x0040_0000, ..Report::default() });
        assert_eq!(fifo.rx.len(), QUERY.len());
        assert_eq!(fifo.writes, [(Register::Status, 0x0040_0000)]);
        assert!(!runtime.prepare_controller_restart());
        assert_eq!(uart_tick(&mut runtime, &mut module, &mut fifo), report);
        runtime.reset_wire();
        module.restart_after_controller_reset(1, SEED);
        controller_ready(&mut runtime, &mut module, &mut fifo);
        assert_eq!(uart_tick(&mut runtime, &mut module, &mut fifo).sent, READY.len());
        assert_eq!(fifo.transmitted(), READY);
    }

    #[test]
    fn configuration_matches_the_reference_rates() {
        let mut uart = Fifo::default();
        assert_eq!(baud_register(115_200), Some(0x00d0_00d0));
        assert_eq!(baud_register(3_000_000), Some(0x0008_0008));
        assert_eq!(baud_register(0), None);
        assert_eq!(baud_register(1), None);
        assert!(!configure_8n1(&mut uart, CLOCK_HZ + 1));
        assert!(uart.writes.is_empty());
        assert!(configure_8n1(&mut uart, 115_200));
        assert_eq!(
            uart.writes,
            [
                (Register::Control, 0xf000_8003),
                (Register::Baud, 0x00d0_00d0),
                (Register::Status, 0x00c0_001c)
            ]
        );
    }

    #[test]
    fn receive_honors_the_buffer_and_acknowledges_only_errors() {
        let mut uart = Fifo { rx: VecDeque::from([1, 2, 3]), status: 0x0040_0001, ..Fifo::default() };
        let mut output = [0; 2];
        assert_eq!(read_fifo(&mut uart, &mut output), 2);
        assert_eq!(output, [1, 2]);
        assert_eq!(read_fifo(&mut uart, &mut output), 1);
        assert_eq!(output[0], 3);
        assert_eq!(read_fifo(&mut uart, &mut output), 0);
        assert_eq!(take_errors(&mut uart), 0x0040_0000);
        assert_eq!(take_errors(&mut uart), 0);
        assert_eq!(uart.status, 1);
        assert_eq!(uart.writes, [(Register::Status, 0x0040_0000)]);
    }

    #[test]
    fn host_busy_and_fifo_full_preserve_the_unsent_frame_suffix() {
        let mut uart = Fifo { tx_slots: 2, ..Fifo::default() };
        let mut sender = UartSender::new();
        sender.enqueue(b"abcd").unwrap();
        let mut busy = false;
        assert_eq!(
            sender.write_pending::<Infallible>(|bytes| Ok(write_fifo(&mut uart, bytes, || {
                core::mem::replace(&mut busy, true)
            }))),
            Ok(1)
        );
        assert_eq!(sender.pending(), b"bcd");
        assert_eq!(
            sender.write_pending::<Infallible>(|bytes| Ok(write_fifo(&mut uart, bytes, || false))),
            Ok(1)
        );
        assert_eq!(sender.pending(), b"cd");
        uart.tx_slots = 2;
        assert_eq!(
            sender.write_pending::<Infallible>(|bytes| Ok(write_fifo(&mut uart, bytes, || false))),
            Ok(2)
        );
        assert!(sender.pending().is_empty());
        assert_eq!(uart.writes, b"abcd".map(|byte| (Register::Transmit, u32::from(byte))));
    }

    impl Registers for &RefCell<Fifo> {
        fn read(&mut self, register: Register) -> u32 {
            self.borrow_mut().read(register)
        }

        fn write(&mut self, register: Register, value: u32) {
            self.borrow_mut().write(register, value);
        }
    }

    #[test]
    fn ram_probe_replies_over_the_fifo_and_stops_on_idle() {
        let uart = RefCell::new(Fifo {
            rx: VecDeque::from([0xaa, 0, 2, 6, 2, 0xf6]), // Identity query.
            tx_slots: 0,
            ..Fifo::default()
        });
        let expected = [
            0xaa, 0, 1, 0x23, 0xdc, // Ready.
            0xaa, 0, 2, 0, 6, 0xf8, // Acknowledgment.
            0xaa, 0, 9, 6, b'A', b'T', b'S', b'2', b'8', b'5', b'1', 0, 0x39, // Identity.
        ];
        let mut polls = 0;
        assert_eq!(
            run_probe(&mut &uart, || {
                let mut uart = uart.borrow_mut();
                polls += 1;
                if polls <= 2 {
                    assert!(uart.writes.is_empty());
                    return Some(true);
                }
                if uart.writes.len() == expected.len() {
                    return None;
                }
                // The wire frees one FIFO slot per poll after the player is ready.
                uart.tx_slots = 1;
                Some(false)
            }),
            Ok(())
        );
        assert_eq!(uart.into_inner().writes, expected.map(|byte| (Register::Transmit, u32::from(byte))));
    }

    #[test]
    fn ram_probe_observes_cancellation_with_the_tx_fifo_full() {
        let mut uart = Fifo::default();
        let mut decisions = [Some(false), Some(false), None].into_iter();
        assert_eq!(run_probe(&mut uart, || decisions.next().unwrap()), Err(Error::Transport));
        assert!(uart.writes.is_empty());
    }
}
