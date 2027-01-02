//! Pipe adapter for running the same virtual peer test on the host and under QEMU.
#![cfg_attr(target_os = "none", no_std, no_main, feature(asm_experimental_arch))]

use core::fmt::{self, Write as _};
use core::mem::MaybeUninit;
use core::ptr;

use ats2851_prototype::avdtp::{Endpoint, Seid};
use ats2851_prototype::classic::h4::{MAX_FRAME, Receiver, SendError, Sender};
use ats2851_prototype::classic::inbox::Inbox;
use ats2851_prototype::classic::native::{Failure, Receive, Transmit, bond_store};
use ats2851_prototype::classic::transport::RtpSeed;
use ats2851_prototype::module::{Module, Output, UartSender};
use ats2851_prototype::{Serial, write_all};

#[path = "../tests/support/adc_dma.rs"]
mod adc_dma;
#[path = "../tests/support/bond_flash.rs"]
mod bond_flash;
#[path = "../src/ram_adc.rs"]
mod ram_adc;
#[path = "../src/ram_hci.rs"]
mod ram_hci;

const SEED: RtpSeed = RtpSeed { sequence: 7, timestamp: 100, ssrc: 0x0102_0304 };

const fn initial_module(sample_rate: u32) -> Module {
    let endpoint = Endpoint {
        seid: Seid::new(1).unwrap(),
        sample_rate,
        channels: 2,
        preferred_bitpool: 53,
        media_mtu: 672,
        timeout_ms: 3000,
    };
    // The small receive MTU forces SDP continuation in the virtual test.
    Module::new(endpoint, 48, SEED).unwrap()
}

struct Pipe<'a, S> {
    port: &'a mut S,
    h4_tx: &'a mut Sender,
    uart_tx: &'a mut UartSender,
    output_failed: bool,
    uart_blocked: bool,
    media_blocked: bool,
}

struct TxBudget {
    h4: usize,
    uart: usize,
}

impl<S: Serial> fmt::Write for Pipe<'_, S> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if !self.output_failed {
            self.output_failed = write_all(self.port, text.as_bytes()).is_err();
        }
        if self.output_failed { Err(fmt::Error) } else { Ok(()) }
    }
}

fn hex<'a>(data: &[u8], output: &'a mut [u8; MAX_FRAME * 2]) -> Option<&'a str> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let text = output.get_mut(..data.len() * 2)?;
    for (&byte, pair) in data.iter().zip(text.as_chunks_mut::<2>().0) {
        *pair = [HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 15)]];
    }
    str::from_utf8(text).ok()
}

impl<S: Serial> Output for Pipe<'_, S> {
    fn uart(&mut self, frame: &[u8]) -> bool {
        if self.uart_blocked {
            return false;
        }
        match self.uart_tx.enqueue(frame) {
            Ok(()) => true,
            Err(SendError::Busy) => false,
            Err(SendError::InvalidPacket) => {
                self.output_failed = true;
                false
            }
        }
    }

    fn hci(&mut self, packet: Transmit<'_>) -> bool {
        // Refuse a first flushable fragment while still accepting
        // reliable signaling and continuations already in progress.
        if matches!(packet, Transmit::Acl(bytes) if self.media_blocked && bytes[1] & 0x30 == 0x20) {
            return false;
        }
        match self.h4_tx.enqueue(packet) {
            Ok(()) => true,
            Err(SendError::Busy) => false,
            Err(SendError::InvalidPacket) => {
                self.output_failed = true;
                false
            }
        }
    }
}

fn drain_frame(
    port: &mut impl Serial,
    frame: &[u8],
    budget: usize,
    complete: &[u8],
    partial: &[u8],
) -> Result<usize, ats2851_prototype::Error> {
    let count = budget.min(frame.len());
    if count != 0 {
        let mut encoded = [0; MAX_FRAME * 2];
        let text = hex(&frame[..count], &mut encoded).expect("bounded transmit frame");
        let prefix = if count == frame.len() { complete } else { partial };
        write_all(port, prefix)?;
        write_all(port, text.as_bytes())?;
        write_all(port, b"\n")?;
    }
    Ok(count)
}

impl<S: Serial> Pipe<'_, S> {
    fn drive(&mut self, module: &mut Module, now: u64, budget: &mut TxBudget) -> Result<(), &'static str> {
        loop {
            module.poll(now, self).map_err(|_| "UART response overflow")?;
            if self.output_failed {
                return Err("pipe output");
            }
            let h4 = self
                .h4_tx
                .write_pending(|frame| {
                    drain_frame(self.port, frame, budget.h4, b"radio h4 ", b"radio h4-more ")
                })
                .map_err(|_| "H4 output")?;
            let uart = self
                .uart_tx
                .write_pending(|frame| {
                    let limit = if self.uart_blocked { 0 } else { budget.uart };
                    drain_frame(self.port, frame, limit, b"uart ", b"uart-more ")
                })
                .map_err(|_| "UART output")?;
            if h4 == 0 && uart == 0 {
                return Ok(());
            }
            budget.h4 -= h4;
            budget.uart -= uart;
        }
    }
}

fn serve(
    port: &mut impl Serial,
    #[cfg(target_os = "none")] storage: &mut core::mem::MaybeUninit<Module>,
    #[cfg(target_os = "none")] inbox_storage: &mut MaybeUninit<Inbox>,
) -> Result<(), &'static str> {
    let mut input = [0; b"h4 ".len() + MAX_FRAME * 2 + 1];
    let sample_rate = match read_line(port, &mut input)? {
        Some(b"boot" | b"boot 44100") => 44_100,
        Some(b"boot 48000") => 48_000,
        None => return Ok(()),
        _ => return Err("expected boot with an optional PCM rate"),
    };
    #[cfg(not(target_os = "none"))]
    let mut storage = initial_module(sample_rate);
    #[cfg(not(target_os = "none"))]
    let module = &mut storage;
    #[cfg(target_os = "none")]
    let module = mips::initialize(storage, sample_rate);
    let mut storage = bond_flash::Model::new();
    let mut h4_rx = Receiver::new();
    #[cfg(not(target_os = "none"))]
    let mut inbox_storage = MaybeUninit::<Inbox>::uninit();
    let inbox = inbox_storage.as_mut_ptr().cast();
    // SAFETY: the returned table is static.
    let rx = unsafe { &*ram_hci::ats2851_module_hci_rx_api() };
    // SAFETY: the fixture owns its aligned inbox.
    if unsafe { (rx.init)(inbox) } != 0 {
        return Err("HCI inbox init");
    }
    let mut h4_tx = Sender::new();
    let mut uart_tx = UartSender::new();
    let mut payload = [0; MAX_FRAME];
    let mut now = 0;
    let mut budget = TxBudget { h4: usize::MAX, uart: usize::MAX };
    let mut uart_blocked = false;
    let mut media_blocked = false;
    let mut capture_offset = 0;
    let mut held_capture = None;
    let mut adc = adc_dma::Fixture::default();
    let mut command = Some(b"boot".as_slice());
    while let Some(line) = command {
        // Identical command streams advance time identically on both CPUs.
        now += 1;
        let mut pipe = Pipe {
            port,
            h4_tx: &mut h4_tx,
            uart_tx: &mut uart_tx,
            output_failed: false,
            uart_blocked,
            media_blocked,
        };
        if let Some(data) = line.strip_prefix(b"uart ") {
            let bytes = decode(data, &mut payload)?;
            let accepted =
                module.receive_uart(now, bytes, &mut pipe).map_err(|_| "UART response overflow")?;
            if accepted != bytes.len() {
                writeln!(pipe, "accepted {accepted}").map_err(|_| "pipe output")?;
            }
        } else if let Some(data) = line.strip_prefix(b"h4 ") {
            let mut bytes = decode(data, &mut payload)?;
            while !bytes.is_empty() {
                let consumed = h4_rx.feed(bytes).map_err(|_| "H4 framing")?;
                bytes = &bytes[consumed..];
                if let Some(packet) = h4_rx.packet() {
                    let (kind, data) = match packet {
                        Receive::Acl(data) => (2, data),
                        Receive::Event(data) => (4, data),
                    };
                    // SAFETY: the packet stays readable until enqueue returns.
                    let status = unsafe { (rx.enqueue)(inbox, data.as_ptr(), data.len() as u32, kind) };
                    // The controller can still deliver old packets before recovery quiesces it.
                    if !matches!(status, 0 | ram_hci::RESET_REQUIRED) {
                        return Err("HCI inbox input");
                    }
                    h4_rx.consume();
                    // SAFETY: the fixture alone owns the module and foreground receiver.
                    let status = unsafe { (rx.drain_one)(inbox, ptr::from_mut(module).cast(), now) };
                    if !matches!(status, 1 | ram_hci::RESET_REQUIRED) {
                        return Err("HCI packet input");
                    }
                    if !bytes.is_empty() {
                        pipe.drive(module, now, &mut budget)?;
                    }
                }
            }
        } else if line == b"sink-delay" {
            match module.sink_delay_tenths_ms() {
                Some(delay) => writeln!(pipe, "delay {delay}"),
                None => writeln!(pipe, "delay off"),
            }
            .map_err(|_| "delay output")?;
        } else if line == b"controller-state" {
            let state = if module.radio_mut().local_addr().is_some() { "ready" } else { "offline" };
            writeln!(pipe, "controller {state}").map_err(|_| "controller state output")?;
        } else if line == b"capture-state" || line == b"hold-capture" {
            let active = module.capture();
            if line == b"hold-capture" {
                held_capture = active;
            }
            match active {
                Some(c) => writeln!(pipe, "capture {} {}", c.sample_rate(), c.channels()),
                None => writeln!(pipe, "capture off"),
            }
            .map_err(|_| "capture output")?;
        } else if let Some(count) =
            line.strip_prefix(b"capture-gap ").or_else(|| line.strip_prefix(b"held-gap "))
        {
            let missing = str::from_utf8(count)
                .map_err(|_| "capture gap length")?
                .parse()
                .map_err(|_| "capture gap length")?;
            let capture = if line.starts_with(b"held-gap ") { held_capture } else { module.capture() };
            let result = match capture.and_then(|capture| module.report_capture_gap(capture, missing)) {
                Some(next) if Some(next) == capture => "unchanged",
                Some(_) => "renewed",
                None => "stale",
            };
            writeln!(pipe, "gap {result}").map_err(|_| "capture gap output")?;
        } else if line == b"dma-start" {
            writeln!(pipe, "dma {}", adc.start(module)).map_err(|_| "DMA output")?;
        } else if line == b"dma-stop" {
            writeln!(pipe, "dma {}", adc.request_stop()).map_err(|_| "DMA output")?;
        } else if let Some(event) = line.strip_prefix(b"dma ") {
            let (code, counts) = adc.poll(module, event, &mut capture_offset)?;
            writeln!(pipe, "dma {code} {} {}", counts.accepted, counts.remaining)
                .map_err(|_| "DMA output")?;
        } else if line == b"pcm" || line.starts_with(b"pcm ") || line == b"held-pcm" {
            let held = line == b"held-pcm";
            let count = if line.starts_with(b"pcm ") {
                str::from_utf8(&line[4..]).map_err(|_| "PCM length")?.parse().map_err(|_| "PCM length")?
            } else {
                256
            };
            let pcm = core::array::from_fn::<_, 256, _>(|i| adc_dma::sample_at(capture_offset + i));
            let pcm = pcm.get(..count).ok_or("PCM length")?;
            let capture = if held { held_capture } else { module.capture() };
            let accepted = capture.and_then(|capture| module.submit_capture(capture, pcm));
            if held && accepted.is_none() {
                writeln!(pipe, "pcm stale").map_err(|_| "PCM output")?;
            } else {
                let consumed = accepted.unwrap_or_default();
                capture_offset = (capture_offset + consumed) & 255;
                writeln!(pipe, "pcm {consumed}").map_err(|_| "PCM output")?;
            }
        } else if line == b"layout" {
            writeln!(pipe, "layout {}", core::mem::size_of::<Module>()).map_err(|_| "layout output")?;
            #[cfg(target_os = "none")]
            writeln!(pipe, "stack {}", mips::stack_watermark()?).map_err(|_| "stack output")?;
        } else if let Some(delay) = line.strip_prefix(b"tick ") {
            let delay =
                str::from_utf8(delay).map_err(|_| "clock delay")?.parse().map_err(|_| "clock delay")?;
            now = now.saturating_add(delay);
        } else if line == b"save-bonds" {
            bond_store::save(&mut storage, module.radio_mut()).map_err(|_| "saving mock storage")?;
        } else if line == b"torn-save-bonds" {
            storage.cut_after = Some(2 * bond_flash::BANK_BYTES - 1);
            let result = bond_store::save(&mut storage, module.radio_mut());
            storage.cut_after = None;
            if result != Err(bond_store::Error::Flash(bond_flash::Fault::PowerLoss)) {
                return Err("mock storage write did not tear");
            }
        } else if line == b"reboot" {
            #[cfg(not(target_os = "none"))]
            {
                *module = initial_module(sample_rate);
            }
            #[cfg(target_os = "none")]
            mips::reinitialize(module, sample_rate);
            h4_rx.reset();
            // SAFETY: the fixture has finished all enqueue and drain calls.
            if unsafe { (rx.reset)(inbox) } != 0 {
                return Err("HCI inbox reset");
            }
            pipe.h4_tx.reset();
            pipe.uart_tx.reset();
            held_capture = None;
            if !bond_store::restore(&mut storage, module.radio_mut()).map_err(|_| "restoring mock storage")? {
                return Err("mock storage has no commit");
            }
        } else if line == b"recover" {
            if !module.radio_mut().requires_reset() {
                return Err("recovering a healthy controller");
            }
            let recovery_seed = RtpSeed { sequence: 101, timestamp: 20_000, ssrc: 0x0506_0708 };
            module.restart_after_controller_reset(now, recovery_seed);
            h4_rx.reset();
            // SAFETY: the fixture has finished all enqueue and drain calls.
            if unsafe { (rx.reset)(inbox) } != 0 {
                return Err("HCI inbox reset");
            }
            pipe.h4_tx.reset();
            pipe.uart_tx.discard_unstarted();
            capture_offset = 0;
        } else if line == b"uart-hold" || line == b"uart-release" {
            uart_blocked = line == b"uart-hold";
            pipe.uart_blocked = uart_blocked;
        } else if line == b"media-hold" || line == b"media-release" {
            media_blocked = line == b"media-hold";
            pipe.media_blocked = media_blocked;
        } else if let Some(count) = line.strip_prefix(b"h4-budget ") {
            budget.h4 = str::from_utf8(count).map_err(|_| "H4 budget")?.parse().map_err(|_| "H4 budget")?;
        } else if line == b"h4-unlimited" {
            budget.h4 = usize::MAX;
        } else if let Some(count) = line.strip_prefix(b"uart-budget ") {
            budget.uart =
                str::from_utf8(count).map_err(|_| "UART budget")?.parse().map_err(|_| "UART budget")?;
        } else if line == b"uart-unlimited" {
            budget.uart = usize::MAX;
        } else if line != b"boot" {
            return Err("invalid command");
        }
        pipe.drive(module, now, &mut budget)?;
        let failure = match module.radio_mut().take_failure() {
            Some(Failure::Discovery(reason)) => writeln!(pipe, "radio discovery_failed {reason:?}"),
            Some(Failure::Security(reason)) => writeln!(pipe, "radio security_failed {reason:?}"),
            Some(Failure::AclStalled) => writeln!(pipe, "radio acl_stalled"),
            Some(Failure::Controller) if module.radio_mut().requires_reset() => {
                writeln!(pipe, "radio controller_fault")
            }
            Some(reason) => {
                let _ = writeln!(pipe, "error {reason:?}");
                return Err("controller failure");
            }
            None => Ok(()),
        };
        failure.and_then(|()| writeln!(pipe, ".")).map_err(|_| "pipe output")?;
        command = read_line(port, &mut input)?;
    }
    Ok(())
}

fn read_line<'a>(port: &mut impl Serial, buffer: &'a mut [u8]) -> Result<Option<&'a [u8]>, &'static str> {
    for index in 0..buffer.len() {
        match port.read(&mut buffer[index..index + 1]).map_err(|_| "pipe input")? {
            0 if index == 0 => return Ok(None),
            0 => return Err("partial command"),
            1 if buffer[index] == b'\n' => return Ok(Some(&buffer[..index])),
            1 => {}
            _ => return Err("invalid input length"),
        }
    }
    Err("command too long")
}

fn decode<'a>(text: &[u8], output: &'a mut [u8]) -> Result<&'a [u8], &'static str> {
    if text == b"-" {
        return Ok(&[]);
    }
    let (pairs, rest) = text.as_chunks::<2>();
    if !rest.is_empty() {
        return Err("odd hex length");
    }
    let output = output.get_mut(..pairs.len()).ok_or("packet too long")?;
    for (&[hi, lo], byte) in pairs.iter().zip(output.iter_mut()) {
        let hi = char::from(hi).to_digit(16).ok_or("invalid hex digit")?;
        let lo = char::from(lo).to_digit(16).ok_or("invalid hex digit")?;
        *byte = ((hi << 4) | lo) as u8;
    }
    Ok(output)
}

#[cfg(not(target_os = "none"))]
fn main() -> Result<(), &'static str> {
    use ats2851_prototype::Error;
    use std::io::{self, Read as _, Write as _};

    struct Host<'a>(io::StdinLock<'a>, io::StdoutLock<'a>);

    impl Serial for Host<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> Result<usize, Error> {
            self.0.read(bytes).map_err(|_| Error::Transport)
        }

        fn write(&mut self, bytes: &[u8]) -> Result<usize, Error> {
            let n = self.1.write(bytes).map_err(|_| Error::Transport)?;
            // Flush complete lines so the fixture can issue the next command.
            if bytes[..n].ends_with(b"\n") {
                self.1.flush().map_err(|_| Error::Transport)?;
            }
            Ok(n)
        }
    }

    serve(&mut Host(io::stdin().lock(), io::stdout().lock()))
}

#[cfg(target_os = "none")]
#[path = "../src/o32.rs"]
mod o32;

#[cfg(target_os = "none")]
mod mips {
    use core::mem::{MaybeUninit, needs_drop};
    use core::ptr;

    use super::{Inbox, Module, SEED, initial_module, o32::Callbacks, serve, write_all};

    const STACK_BYTES: usize = 64 * 1024;
    static INITIAL: Module = initial_module(44_100);
    static mut MODULE_STORAGE: MaybeUninit<Module> = MaybeUninit::uninit();
    static mut INBOX_STORAGE: MaybeUninit<Inbox> = MaybeUninit::uninit();
    const _: () = assert!(!needs_drop::<Module>());

    core::arch::global_asm!(include_str!("../src/qemu-user.s"), entry = sym run, stack_bytes = const STACK_BYTES);
    core::arch::global_asm!(include_str!("../src/memory.s"));

    unsafe extern "C" {
        fn ats2851_stack_watermark() -> usize;
    }

    pub(super) fn stack_watermark() -> Result<usize, &'static str> {
        // SAFETY: the emulator entry point fills the aligned stack region
        // before switching to Rust. The assembly scanner is read-only.
        let used = unsafe { ats2851_stack_watermark() };
        if used == STACK_BYTES {
            return Err("emulator stack watermark reached its lower boundary");
        }
        Ok(used)
    }

    pub(super) fn initialize(storage: &mut MaybeUninit<Module>, sample_rate: u32) -> &mut Module {
        // SAFETY: the module template is initialized and separate from the
        // caller's writable storage. The copy initializes the whole slot.
        let module = unsafe {
            ptr::copy_nonoverlapping(&INITIAL, storage.as_mut_ptr(), 1);
            storage.assume_init_mut()
        };
        assert!(module.configure_boot(sample_rate, SEED));
        module
    }

    pub(super) fn reinitialize(module: &mut Module, sample_rate: u32) {
        // SAFETY: the live instance is exclusively borrowed, needs no
        // destructor and is separate from the initial-state template.
        unsafe { ptr::copy_nonoverlapping(&INITIAL, module, 1) }
        assert!(module.configure_boot(sample_rate, SEED));
    }

    extern "C" fn run(mut callbacks: &Callbacks) -> i32 {
        // SAFETY: this single-threaded program enters run once from _start.
        let (storage, inbox) = unsafe { (&mut *(&raw mut MODULE_STORAGE), &mut *(&raw mut INBOX_STORAGE)) };
        if let Err(message) = serve(&mut callbacks, storage, inbox) {
            let _ = write_all(&mut callbacks, b"error ");
            let _ = write_all(&mut callbacks, message.as_bytes());
            let _ = write_all(&mut callbacks, b"\n");
            return 1;
        }
        0
    }

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
        loop {
            core::hint::spin_loop();
        }
    }
}
