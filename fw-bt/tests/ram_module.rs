use ats2851_prototype::classic::inbox::{Fault as InboxFault, Inbox};
use ats2851_prototype::classic::native::Receive;
use ats2851_prototype::classic::native::bond_store::{BODY_LEN, Bank, Flash, MARKER_LEN};
use ats2851_prototype::classic::security::LinkKey;
use ats2851_prototype::classic::transport::RtpSeed;
use ats2851_prototype::module::Module;
use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::mem::{MaybeUninit, align_of, size_of};
use core::ptr;
use core::slice;
use orpheus_bt::{Addr, frame};

#[path = "support/bond_flash.rs"]
mod bond_flash;
#[path = "../src/hci_probe.rs"]
mod hci_probe;
#[path = "../src/irq_probe.rs"]
mod irq_probe;
#[path = "../src/ram_adc.rs"]
mod ram_adc;
#[path = "../src/ram_hci.rs"]
mod ram_hci;
#[path = "../src/ram_layout.rs"]
mod ram_layout;
#[path = "../src/ram_module.rs"]
mod ram_module;
#[path = "../src/ram_tick.rs"]
mod ram_tick;
#[path = "../src/ram_uart.rs"]
mod ram_uart;
#[path = "../src/reference_hci_probe.rs"]
mod reference_hci_probe;
#[path = "../src/sram_probe.rs"]
mod sram_probe;
#[path = "../src/timer_probe.rs"]
mod timer_probe;
use ram_module::{Api, BondFlash, CaptureInfo, Outputs, ats2851_module_api, ats2851_module_bonds_api};
use reference_hci_probe::{ats2851_reference_hci_bind_host, ats2851_reference_hci_host_received};

#[derive(Default)]
struct Wire {
    uart: RefCell<Vec<Vec<u8>>>,
    hci: RefCell<Vec<(u32, Vec<u8>)>>,
    blocks_hci: Cell<bool>,
    blocks_uart: Cell<bool>,
    hci_fault: Cell<bool>,
}

unsafe extern "C" fn uart(context: *mut c_void, data: *const u8, count: u32) -> i32 {
    // SAFETY: the test supplies this wire and the API callback owns the slice for this call.
    let wire = unsafe { &*context.cast::<Wire>() };
    if wire.blocks_uart.get() {
        return 0;
    }
    wire.uart.borrow_mut().push(unsafe { slice::from_raw_parts(data, count as usize) }.to_vec());
    1
}

unsafe extern "C" fn hci(context: *mut c_void, kind: u32, data: *const u8, count: u32) -> i32 {
    // SAFETY: the test supplies this wire and the API callback owns the slice for this call.
    let wire = unsafe { &*context.cast::<Wire>() };
    if wire.blocks_hci.get() {
        return 0;
    }
    wire.hci.borrow_mut().push((kind, unsafe { slice::from_raw_parts(data, count as usize) }.to_vec()));
    if wire.hci_fault.get() { -2 } else { 1 }
}

const STARTUP: [(u16, &[u8]); 6] = [
    (0x0c03, &[0x0e, 4, 1, 3, 0x0c, 0]),
    (0x1003, &[0x0e, 12, 1, 3, 0x10, 0, 4, 0, 0, 0, 0, 0, 8, 0]),
    (0x1009, &[0x0e, 10, 1, 9, 0x10, 0, 1, 2, 3, 4, 5, 6]),
    (0x0c01, &[0x0e, 4, 1, 1, 0x0c, 0]),
    (0x0c56, &[0x0e, 4, 1, 0x56, 0x0c, 0]),
    (0x1005, &[0x0e, 11, 1, 5, 0x10, 0, 64, 0, 0, 2, 0, 0, 0]),
];

#[test]
fn stock_hci_host_callback_keeps_its_inbox_until_detached() {
    let mut inbox = Inbox::new();
    let mut other = Inbox::new();
    let state = ptr::from_mut(&mut inbox).cast();
    let other_state = ptr::from_mut(&mut other).cast();
    let event = [0x0e, 4, 1, 3, 0x0c, 0];
    // SAFETY: both inboxes and the supplied packet are live for the calls.
    // This test owns the callback binding and performs every call in sequence.
    unsafe {
        assert_eq!(ats2851_reference_hci_bind_host(state, 1), 0);
        assert_eq!(ats2851_reference_hci_bind_host(other_state, 1), 1);
        assert_eq!(ats2851_reference_hci_bind_host(other_state, 0), 1);
        ats2851_reference_hci_host_received(ptr::null(), 0, 3);
        assert!(!inbox.needs_service());

        ats2851_reference_hci_host_received(event.as_ptr(), event.len() as u32, 4);
        assert!(inbox.needs_service());
        assert!(!other.needs_service());
        assert_eq!(ats2851_reference_hci_bind_host(state, 0), 0);
        assert_eq!(ats2851_reference_hci_bind_host(other_state, 1), 0);
        ats2851_reference_hci_host_received(event.as_ptr(), event.len() as u32 - 1, 4);
        assert_eq!(other.fault(), Some(InboxFault::Malformed));
        assert_eq!(inbox.fault(), None);
        assert_eq!(ats2851_reference_hci_bind_host(other_state, 0), 0);
    }
}

/// 2026-11-29. A reply delivered during UART polling was drained after
/// that poll without giving HCI startup another tick. A burst delivered
/// before the poll could also leave profile events and UART replies queued.
#[test]
fn regress_reference_tick_keeps_servicing_queued_input() {
    struct Controller<'a> {
        inbox: &'a Inbox,
        opcode: Cell<u16>,
        reply_on_uart_read: Cell<Option<&'static [u8]>>,
        uart_busy: Cell<bool>,
        uart_bytes: RefCell<Vec<u8>>,
    }

    unsafe extern "C" fn worker() -> i32 {
        0
    }

    unsafe extern "C" fn read(context: *mut c_void, _: u32) -> u32 {
        // SAFETY: the caller supplies the live model as its UART context.
        let controller = unsafe { &*context.cast::<Controller<'_>>() };
        if let Some(reply) = controller.reply_on_uart_read.take() {
            let _ = controller.inbox.enqueue(Receive::Event(reply));
        }
        1 << 5
    }

    unsafe extern "C" fn write(context: *mut c_void, _: u32, byte: u32) {
        // SAFETY: the caller supplies the live model as its UART context.
        let controller = unsafe { &*context.cast::<Controller<'_>>() };
        controller.uart_bytes.borrow_mut().push(byte as u8);
    }

    unsafe extern "C" fn busy(context: *mut c_void) -> u32 {
        // SAFETY: the caller supplies the live model as its UART context.
        let controller = unsafe { &*context.cast::<Controller<'_>>() };
        u32::from(controller.uart_busy.get())
    }

    unsafe extern "C" fn transmit(context: *mut c_void, kind: u32, packet: *const u8, count: u32) -> i32 {
        if kind != 1 || count < 3 {
            return 0;
        }
        // SAFETY: the UART driver supplies the live model and a complete command.
        let (controller, opcode) =
            unsafe { (&*context.cast::<Controller<'_>>(), [packet.read(), packet.add(1).read()]) };
        let opcode = u16::from_le_bytes(opcode);
        controller.opcode.set(opcode);
        if opcode == 0x1003 {
            let _ = controller.inbox.enqueue(Receive::Event(STARTUP[1].1));
        }
        1
    }

    let mut module = MaybeUninit::<Module>::uninit();
    let mut uart = MaybeUninit::<ram_uart::State>::uninit();
    let inbox = Inbox::new();
    let controller = Controller {
        inbox: &inbox,
        opcode: Cell::new(0),
        reply_on_uart_read: Cell::new(None),
        uart_busy: Cell::new(false),
        uart_bytes: RefCell::new(Vec::new()),
    };
    let io = ram_uart::Io {
        context: ptr::from_ref(&controller).cast_mut().cast(),
        read: Some(read),
        write: Some(write),
        host_busy: Some(busy),
        hci: Some(transmit),
    };
    let binding = ram_tick::Binding {
        module: module.as_mut_ptr().cast(),
        inbox: ptr::from_ref(&inbox).cast(),
        worker: Some(worker),
        uart: uart.as_mut_ptr().cast(),
        uart_io: &io,
        adc: ptr::null_mut(),
        adc_io: ptr::null(),
        adc_copy: None,
    };
    let mut report = ram_tick::Report::default();
    let seed = RtpSeed { sequence: 0, timestamp: 0, ssrc: 1 };
    // SAFETY: the test owns the initialized binding and disjoint live states and report.
    unsafe {
        assert_eq!(((*ats2851_module_api()).init)(binding.module, 48_000, &seed), 0);
        assert_eq!(((*ram_uart::ats2851_module_uart_api()).init)(binding.uart, 1), 0);

        assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, 0, 1, &mut report), 0);
        assert_eq!(
            (controller.opcode.get(), report.controller_status, report.controller.inbound_packets),
            (0x0c03, 1, 0)
        );

        controller.reply_on_uart_read.set(Some(STARTUP[0].1));
        assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, 1, 1, &mut report), 0);
        assert_eq!(
            (controller.opcode.get(), report.controller_status, report.controller.inbound_packets),
            (0x0c03, 1, 1)
        );
        assert!(!inbox.needs_service());

        assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, 2, 1, &mut report), 0);
        assert_eq!(
            (controller.opcode.get(), report.controller_status, report.controller.inbound_packets),
            (0x1003, 1, 1)
        );
        assert_eq!(report.uart_status, 0);
        assert_eq!(report.adc_status, 5);
        assert!(!inbox.needs_service());

        assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, 3, 1, &mut report), 0);
        assert_eq!(controller.opcode.get(), 0x1009);

        assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, 4, 1, &mut report), 0);
        assert_eq!(report.controller_status, 0);
        assert_eq!(report.controller.inbound_packets, 0);

        for (time, (_, reply)) in (5..).zip(&STARTUP[2..]) {
            inbox.enqueue(Receive::Event(reply)).unwrap();
            assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, time, 1, &mut report), 0);
        }
        assert_eq!(*controller.uart_bytes.borrow(), [0xaa, 0, 1, 0x23, 0xdc]);

        let mut command = [0; 8];
        let count = frame::encode(0, &[0x0f, 0x0c, 0x03], &mut command).unwrap();
        let wire = Wire::default();
        let outputs = Outputs { context: ptr::from_ref(&wire).cast_mut().cast(), uart: self::uart, hci };
        assert_eq!(
            ((*ats2851_module_api()).uart)(binding.module, 9, command.as_ptr(), count as u32, &outputs),
            count as i32
        );
        assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, 9, 1, &mut report), 0);
        assert_eq!(controller.opcode.get(), 0x0401);
        inbox.enqueue(Receive::Event(&[0x0f, 4, 0, 1, 1, 4])).unwrap();
        assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, 10, 1, &mut report), 0);

        let mut inquiry = vec![2, 15 * 14 + 1, 15];
        for id in 1..=15 {
            inquiry.extend_from_slice(&[id, 0, 2, 3, 4, 5, 1, 0, 0, 0x24, 4, 0x14, 0, 0]);
        }
        inbox.enqueue(Receive::Event(&inquiry)).unwrap();
        assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, 11, 1, &mut report), 0);
        assert_eq!(report.controller.inbound_packets, 1);
        assert_eq!(report.controller_status, 1);
        assert!(!inbox.needs_service());

        controller.uart_busy.set(true);
        assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, 12, 1, &mut report), 0);
        assert_eq!(report.uart.sent, 0);
        assert_eq!(report.controller_status, 0);
        controller.uart_busy.set(false);
        for now in 13..=30 {
            assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, now, 1, &mut report), 0);
            if report.controller_status == 0 {
                break;
            }
            assert_eq!(report.controller_status, 1);
        }
        assert_eq!(report.controller_status, 0);
        let mut results = 0;
        frame::Decoder::new().feed(&controller.uart_bytes.borrow(), |event| {
            results += usize::from(event.id == 3);
        });
        assert_eq!(results, 15);
    }
}

fn startup(api: &Api, state: *mut c_void, wire: &Wire, out: &Outputs, now: u64) {
    for (opcode, acknowledgment) in STARTUP {
        // SAFETY: the test owns initialized state, buffers and callbacks for these calls.
        assert_eq!(unsafe { (api.poll)(state, now, out) }, 0);
        let (kind, command) = wire.hci.borrow_mut().pop().expect("next command");
        assert_eq!(kind, 1);
        assert_eq!(&command[..2], &opcode.to_le_bytes());
        assert!(wire.hci.borrow().is_empty());
        assert_eq!(
            unsafe { (api.hci)(state, now, 4, acknowledgment.as_ptr(), acknowledgment.len() as u32) },
            0
        );
    }
}

#[test]
fn raw_packet_callbacks_start_the_player_uart_and_recover_from_a_controller_fault() {
    // SAFETY: the returned table is a static with the advertised calling convention.
    let api = unsafe { &*ats2851_module_api() };
    assert_eq!(api.version, 1);
    assert_eq!(api.state_bytes as usize, size_of::<Module>());
    assert_eq!(api.state_align as usize, align_of::<Module>());
    let mut storage = MaybeUninit::<Module>::uninit();
    let state = storage.as_mut_ptr().cast();
    let seed = RtpSeed { sequence: 7, timestamp: 100, ssrc: 0x0102_0304 };
    let wire = Wire { blocks_uart: Cell::new(true), blocks_hci: Cell::new(true), ..Wire::default() };
    let out = Outputs { context: ptr::from_ref(&wire).cast_mut().cast(), uart, hci };
    let query = [0xaa, 0, 2, 6, 2, 0xf6];
    const READY: [u8; 5] = [0xaa, 0, 1, 0x23, 0xdc];

    // SAFETY: the test supplies aligned storage and valid arguments throughout.
    unsafe {
        assert_eq!((api.init)(state, 96_000, &seed), -1);
        assert_eq!((api.init)(state, 48_000, &seed), 0);
        assert_eq!((api.poll)(state, 0, &out), 0);
        assert!(wire.hci.borrow().is_empty());
        wire.blocks_hci.set(false);
        startup(api, state, &wire, &out, 1);
        assert_eq!((api.poll)(state, 2, &out), 0);
        assert!(wire.uart.borrow().is_empty());
        assert_eq!((api.uart)(state, 2, query.as_ptr(), query.len() as u32, &out), 0);
        wire.blocks_uart.set(false);
        assert_eq!((api.poll)(state, 3, &out), 0);
        assert_eq!(wire.uart.borrow_mut().pop().unwrap(), READY);
        assert_eq!((api.uart)(state, 3, query.as_ptr(), query.len() as u32, &out), query.len() as i32);
        assert_eq!(wire.uart.borrow()[0], [0xaa, 0, 2, 0, 6, 0xf8]);
        assert_eq!(&wire.uart.borrow()[1][4..12], b"ATS2851\0");
        wire.uart.borrow_mut().clear();

        assert_eq!((api.hci)(state, 4, 4, [0x10, 1, 1].as_ptr(), 3), -4);
        assert_eq!((api.poll)(state, 4, &out), -4);
        assert!(wire.hci.borrow().is_empty());
        assert_eq!((api.restart)(state, 5, &RtpSeed { sequence: 8, ..seed }), 0);
        assert_eq!((api.uart)(state, 5, query.as_ptr(), query.len() as u32, &out), query.len() as i32);
        assert!(wire.uart.borrow().is_empty());
        let mut info = MaybeUninit::<CaptureInfo>::uninit();
        assert_eq!((api.capture)(state, info.as_mut_ptr()), 0);
        assert_eq!((api.pcm)(state, 0, ptr::null(), 0), -5);
        assert_eq!((api.gap)(state, 0, 128), -5);
        startup(api, state, &wire, &out, 6);
        assert_eq!((api.poll)(state, 7, &out), 0);
        assert_eq!(*wire.uart.borrow(), [READY]);
    }
}

/// 2026-11-29. A negative dispatcher result could resend a packet whose
/// acceptance was uncertain, because the runtime treated it as backpressure.
#[test]
fn regress_negative_hci_send_requires_reset_before_retry() {
    unsafe extern "C" fn worker() -> i32 {
        0
    }

    unsafe extern "C" fn read_uart(_: *mut c_void, _: u32) -> u32 {
        1 << 5
    }

    unsafe extern "C" fn write_uart(_: *mut c_void, _: u32, _: u32) {}

    unsafe extern "C" fn busy(_: *mut c_void) -> u32 {
        0
    }

    let mut module = MaybeUninit::<Module>::uninit();
    let mut uart_state = MaybeUninit::<ram_uart::State>::uninit();
    let state = module.as_mut_ptr().cast();
    let fifo = uart_state.as_mut_ptr().cast();
    let seed = RtpSeed { sequence: 0, timestamp: 0, ssrc: 1 };
    let mut counts = ram_uart::Counts::default();
    let wire = Wire { hci_fault: Cell::new(true), ..Wire::default() };
    let context = ptr::from_ref(&wire).cast_mut().cast();
    let out = Outputs { context, uart, hci };
    let io = ram_uart::Io {
        context,
        read: Some(read_uart),
        write: Some(write_uart),
        host_busy: Some(busy),
        hci: Some(hci),
    };
    // SAFETY: each ABI call uses live, aligned and disjoint state and callbacks.
    unsafe {
        let api = &*ats2851_module_api();
        let uart_api = &*ram_uart::ats2851_module_uart_api();
        assert_eq!((api.init)(state, 48_000, &seed), 0);
        assert_eq!((api.poll)(state, 0, &out), -4);
        assert_eq!((api.poll)(state, 1, &out), -4);
        assert_eq!(*wire.hci.borrow(), [(1, vec![3, 0x0c, 0])]);
        assert!(wire.uart.borrow().is_empty());

        assert_eq!((api.restart)(state, 2, &RtpSeed { sequence: 1, ..seed }), 0);
        assert_eq!((uart_api.init)(fifo, 1), 0);
        wire.hci.borrow_mut().clear();
        assert_eq!((uart_api.poll)(fifo, state, 2, &io, &mut counts), -4);
        assert_eq!((uart_api.poll)(fifo, state, 3, &io, &mut counts), -4);
        assert_eq!(*wire.hci.borrow(), [(1, vec![3, 0x0c, 0])]);

        let inbox = Inbox::new();
        let binding = ram_tick::Binding {
            module: state,
            inbox: ptr::from_ref(&inbox).cast(),
            worker: Some(worker),
            uart: fifo,
            uart_io: &io,
            adc: ptr::null_mut(),
            adc_io: ptr::null(),
            adc_copy: None,
        };
        let mut report = ram_tick::Report::default();
        assert_eq!((api.restart)(state, 4, &RtpSeed { sequence: 2, ..seed }), 0);
        wire.hci.borrow_mut().clear();
        assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, 4, 1, &mut report), 0);
        assert_eq!((report.controller_status, report.uart_status), (-4, -4));
        assert_eq!(ram_tick::ats2851_reference_runtime_tick(&binding, 5, 1, &mut report), 0);
        assert_eq!((report.controller_status, report.uart_status), (-4, 5));
        assert_eq!(*wire.hci.borrow(), [(1, vec![3, 0x0c, 0])]);
    }
}

fn bank(raw: u32) -> Bank {
    match raw {
        0 => Bank::A,
        1 => Bank::B,
        _ => panic!("journal supplied an invalid bank"),
    }
}

unsafe extern "C" fn read_flash(
    ctx: *mut c_void,
    raw_bank: u32,
    body: *mut u8,
    body_bytes: u32,
    marker: *mut u8,
    marker_bytes: u32,
) -> i32 {
    assert_eq!((body_bytes as usize, marker_bytes as usize), (BODY_LEN, MARKER_LEN));
    // SAFETY: the journal provides two writable arrays for the call and the test owns `ctx`.
    let (flash, body, marker) = unsafe {
        (
            &mut *ctx.cast::<bond_flash::Model>(),
            &mut *body.cast::<[u8; BODY_LEN]>(),
            &mut *marker.cast::<[u8; MARKER_LEN]>(),
        )
    };
    i32::from(flash.read(bank(raw_bank), body, marker).is_err())
}

unsafe extern "C" fn erase_flash(ctx: *mut c_void, raw_bank: u32) -> i32 {
    // SAFETY: the test owns the model and supplies its pointer in the table.
    let flash = unsafe { &mut *ctx.cast::<bond_flash::Model>() };
    i32::from(flash.erase(bank(raw_bank)).is_err())
}

unsafe extern "C" fn program_flash(
    ctx: *mut c_void,
    raw_bank: u32,
    part: u32,
    data: *const u8,
    count: u32,
) -> i32 {
    // SAFETY: the journal provides the borrowed bytes and the test owns `ctx`.
    let (flash, bytes) =
        unsafe { (&mut *ctx.cast::<bond_flash::Model>(), slice::from_raw_parts(data, count as usize)) };
    let bank = bank(raw_bank);
    let result = match part {
        0 => flash.write_body(bank, bytes.try_into().unwrap()),
        1 => flash.write_marker(bank, bytes.try_into().unwrap()),
        _ => panic!("journal supplied an invalid program part"),
    };
    i32::from(result.is_err())
}

#[test]
fn bond_callbacks_recover_a_torn_forget_across_runtime_reinitialization() {
    // SAFETY: both getters return static ABI tables.
    let (api, bonds) = unsafe { (&*ats2851_module_api(), &*ats2851_module_bonds_api()) };
    assert_eq!(bonds.version, 2);
    assert_eq!(bonds.can_persist, 1);
    assert_eq!(bonds.body_bytes as usize, BODY_LEN);
    assert_eq!(bonds.marker_bytes as usize, MARKER_LEN);

    let mut storage = MaybeUninit::<Module>::uninit();
    let state = storage.as_mut_ptr().cast();
    let mut model = bond_flash::Model::new();
    let model = &raw mut model;
    let flash = BondFlash {
        context: model.cast(),
        read: Some(read_flash),
        erase: Some(erase_flash),
        program: Some(program_flash),
    };
    let read_only = BondFlash { erase: None, program: None, ..flash };
    let seed = RtpSeed { sequence: 1, timestamp: 2, ssrc: 3 };
    let address = Addr([8, 1, 2, 3, 4, 5]);
    let key = LinkKey::new([0x61; 16], 4).unwrap();
    let wire = Wire::default();
    let out = Outputs { context: ptr::from_ref(&wire).cast_mut().cast(), uart, hci };
    let mut forget = [0; frame::MAX_TX_FRAME];
    let count = frame::encode(0x2b, &address.0, &mut forget).unwrap() as u32;

    // SAFETY: all calls use initialized exclusive state and live callback tables.
    unsafe {
        assert_eq!((api.init)(state, 44_100, &seed), 0);
        assert_eq!((bonds.restore)(state, &read_only), 0);
        assert_eq!((bonds.save)(state, &read_only), -1);
        assert_eq!((*model).bytes_written, 0);
        (&mut *state.cast::<Module>()).radio_mut().load_bond(address, b"Headphones", key);
        assert_eq!((bonds.save)(state, &flash), 1);
        let written = (*model).bytes_written;
        assert_eq!((bonds.save)(state, &flash), 0);
        assert_eq!((*model).bytes_written, written);

        for (cut, result) in [(true, -6), (false, 1)] {
            assert_eq!((api.init)(state, 44_100, &seed), 0);
            assert_eq!((bonds.restore)(state, &read_only), 1);
            assert!((&mut *state.cast::<Module>()).radio_mut().bond_key(address) == Some(key));
            startup(api, state, &wire, &out, 1);
            assert_eq!((api.poll)(state, 2, &out), 0);
            assert_eq!((api.uart)(state, 3, forget.as_ptr(), count, &out), count as i32);
            assert!((&mut *state.cast::<Module>()).radio_mut().bond_key(address).is_none());
            (*model).cut_after = cut.then_some(bond_flash::BANK_BYTES + BODY_LEN + 2);
            assert_eq!((bonds.save)(state, &flash), result);
        }

        assert_eq!((api.init)(state, 48_000, &seed), 0);
        assert_eq!((bonds.restore)(state, &read_only), 1);
        assert!((&mut *state.cast::<Module>()).radio_mut().bond_key(address).is_none());
        assert_eq!((bonds.save)(state, &flash), 0);
    }
}
