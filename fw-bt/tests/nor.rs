use ats2851_prototype::nor::{self, AddressMode, EraseType, Error, Transfer};
use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::slice;

#[path = "../src/nor_probe.rs"]
mod nor_probe;
use nor_probe::{
    NorBus, NorCapture, NorInfo, ReferenceNor, ats2851_probe_nor_capture_init,
    ats2851_probe_nor_capture_step, ats2851_probe_nor_capture_step_verified, ats2851_probe_nor_info,
    ats2851_probe_nor_reference_read,
};

struct Model {
    id: [u8; 3],
    sfdp: [u8; 384],
    commands: Vec<(Vec<u8>, usize)>,
    fail: bool,
    short_array_read: bool,
}

impl Model {
    fn new() -> Self {
        let mut model = Self {
            id: [0xef, 0x40, 0x15],
            sfdp: [0; 384],
            commands: Vec::new(),
            fail: false,
            short_array_read: false,
        };
        model.sfdp[..16].copy_from_slice(b"SFDP\x00\x01\x00\xff\x00\x00\x01\x09\x40\x00\x00\xff");
        model.sfdp[0x44..0x48].copy_from_slice(&0x00ff_ffffu32.to_le_bytes());
        model.sfdp[0x40 + 28..0x40 + 32].copy_from_slice(&[12, 0x20, 16, 0xd8]);
        model
    }
}

impl Transfer for Model {
    type Error = ();

    fn read(&mut self, command: &[u8], data: &mut [u8]) -> Result<(), ()> {
        self.commands.push((command.to_vec(), data.len()));
        if self.fail {
            return Err(());
        }
        match *command {
            [0x9f] => data.copy_from_slice(&self.id),
            [0x5a, high, middle, low, 0] => {
                let address = u32::from_be_bytes([0, high, middle, low]) as usize;
                data.copy_from_slice(self.sfdp.get(address..address + data.len()).ok_or(())?);
            }
            [0x03, _, _, _] => {
                let count = data.len() - usize::from(self.short_array_read);
                data[..count].fill(0x55);
            }
            _ => panic!("unexpected NOR command"),
        }
        Ok(())
    }
}

#[test]
fn reads_jedec_id_and_legacy_geometry_then_bounds_array_reads() {
    let mut bus = Model::new();
    let mut data = [0; 3];
    assert_eq!(nor::identify(&mut bus), Ok([0xef, 0x40, 0x15]));
    let geometry = nor::geometry(&mut bus).unwrap();
    assert_eq!(geometry.capacity_bytes, 2 * 1024 * 1024);
    assert_eq!(geometry.page_bytes, 0);
    assert_eq!(geometry.address_mode, AddressMode::Three);
    assert!(!geometry.sector_map_present);
    assert_eq!(geometry.erase[0], EraseType { bytes: 4096, opcode: 0x20 });
    assert_eq!(geometry.erase[1], EraseType { bytes: 65536, opcode: 0xd8 });
    assert_eq!(geometry.erase[2..], [EraseType::default(); 2]);
    let end = geometry.capacity_bytes;
    assert_eq!(nor::read_24(&mut bus, &geometry, end - 3, &mut data), Ok(()));
    assert_eq!(data, [0x55; 3]);
    assert_eq!(nor::read_24(&mut bus, &geometry, end - 2, &mut data), Err(Error::Range));
    assert_eq!(nor::read_24(&mut bus, &geometry, end, &mut []), Ok(()));
    assert_eq!(
        bus.commands,
        [
            (vec![0x9f], 3),
            (vec![0x5a, 0, 0, 0, 0], 8),
            (vec![0x5a, 0, 0, 8, 0], 8),
            (vec![0x5a, 0, 0, 0x40, 0], 36),
            (vec![0x03, 0x1f, 0xff, 0xfd], 3),
        ]
    );
}

#[test]
fn selects_newer_basic_table_and_reports_the_sector_map() {
    let mut bus = Model::new();
    bus.sfdp[6] = 2;
    bus.sfdp[16..32].copy_from_slice(b"\x81\x00\x01\x01\x80\x00\x00\xff\x00\x06\x01\x10\x20\x01\x00\xff");
    bus.sfdp.copy_within(0x40..0x40 + 36, 0x120);
    bus.sfdp[0x122] = 0x02;
    bus.sfdp[0x124..0x128].copy_from_slice(&0x8000_001cu32.to_le_bytes());
    bus.sfdp[0x120 + 40] = 0x80;
    let geometry = nor::geometry(&mut bus).unwrap();
    assert_eq!(geometry.capacity_bytes, 32 * 1024 * 1024);
    assert_eq!(geometry.page_bytes, 256);
    assert_eq!(geometry.address_mode, AddressMode::ThreeOrFour);
    assert!(geometry.sector_map_present);
    assert_eq!(bus.commands.last(), Some(&(vec![0x5a, 0, 1, 0x20, 0], 44)));
    assert_eq!(nor::read_24(&mut bus, &geometry, 0x00ff_fffe, &mut [0; 2]), Ok(()));
    assert_eq!(nor::read_24(&mut bus, &geometry, 0x00ff_fffe, &mut [0; 3]), Err(Error::Range));
    bus.sfdp[0x122] = 0x04;
    let four = nor::geometry(&mut bus).unwrap();
    assert_eq!(nor::read_24(&mut bus, &four, 0, &mut [0; 1]), Err(Error::AddressMode));
}

#[test]
fn reports_all_erase_types_in_a_captured_sst26vf064b_table() {
    // Header and used part of the BFPT from the Linux SPI NOR testing documentation.
    let captured = [
        0x53, 0x46, 0x44, 0x50, 0x06, 0x01, 0x02, 0xff, 0x00, 0x06, 0x01, 0x10, 0x30, 0x00, 0x00, 0xff, 0x81,
        0x00, 0x01, 0x06, 0x00, 0x01, 0x00, 0xff, 0xbf, 0x00, 0x01, 0x18, 0x00, 0x02, 0x00, 0x01, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfd, 0x20, 0xf1,
        0xff, 0xff, 0xff, 0xff, 0x03, 0x44, 0xeb, 0x08, 0x6b, 0x08, 0x3b, 0x80, 0xbb, 0xfe, 0xff, 0xff, 0xff,
        0xff, 0xff, 0x00, 0xff, 0xff, 0xff, 0x44, 0x0b, 0x0c, 0x20, 0x0d, 0xd8, 0x0f, 0xd8, 0x10, 0xd8, 0x20,
        0x91, 0x48, 0x24, 0x80, 0x6f, 0x1d, 0x81,
    ];
    let mut bus = Model::new();
    bus.sfdp[..captured.len()].copy_from_slice(&captured);
    let geometry = nor::geometry(&mut bus).unwrap();
    assert_eq!(geometry.capacity_bytes, 8 * 1024 * 1024);
    assert_eq!(geometry.page_bytes, 256);
    assert_eq!(geometry.address_mode, AddressMode::Three);
    assert!(geometry.sector_map_present);
    assert_eq!(
        geometry.erase.map(|unit| (unit.bytes, unit.opcode)),
        [(4096, 0x20), (8192, 0xd8), (32768, 0xd8), (65536, 0xd8)]
    );
}

#[test]
fn rejects_invalid_ranges_and_fields_before_reporting_geometry() {
    for (offset, value) in [
        (9 + 3, [0xfc, 0xff, 0xff, 0xff]),
        (0x42, [6, 0, 0, 0]),
        (0x44, 0x8000_0040u32.to_le_bytes()),
        (0x40 + 28, [32, 0x20, 0, 0]),
    ] {
        let mut bus = Model::new();
        bus.sfdp[offset..offset + 4].copy_from_slice(&value);
        assert_eq!(nor::geometry(&mut bus), Err(Error::InvalidSfdp));
    }
}

unsafe extern "C" fn transfer(
    context: *mut c_void,
    command: *const u8,
    command_bytes: u32,
    data: *mut u8,
    data_bytes: u32,
) -> i32 {
    // SAFETY: the probe provides valid buffers and the test owns the model.
    unsafe {
        let model = &mut *context.cast::<Model>();
        let command = slice::from_raw_parts(command, command_bytes as usize);
        let data = slice::from_raw_parts_mut(data, data_bytes as usize);
        i32::from(model.read(command, data).is_err())
    }
}

#[test]
fn ram_probe_preserves_id_when_the_chip_has_no_sfdp() {
    let mut model = Model::new();
    let model = &raw mut model;
    let bus = NorBus { context: model.cast(), read: Some(transfer) };
    let mut info = NorInfo::default();
    // SAFETY: the callback table and output record have separate live storage.
    unsafe {
        assert_eq!(ats2851_probe_nor_info(&bus, &mut info), 0);
        assert_eq!(info.jedec_id, 0xef4015);
        assert_eq!(info.capacity_bytes, 2 * 1024 * 1024);
        (*model).sfdp.fill(0xff);
        assert_eq!(ats2851_probe_nor_info(&bus, &mut info), 4);
        assert_eq!((info.jedec_id, info.capacity_bytes), (0xef4015, 0));
        (*model).id = [0xff; 3];
        assert_eq!(ats2851_probe_nor_info(&bus, &mut info), 3);
        assert_eq!((info.jedec_id, info.capacity_bytes), (0, 0));
        (*model).fail = true;
        assert_eq!(ats2851_probe_nor_info(&bus, &mut info), 2);
        assert_eq!(ats2851_probe_nor_info(&NorBus { read: None, ..bus }, &mut info), 1);
    }
}

#[derive(Default)]
struct CaptureSink {
    status: i32,
    offered: Vec<(u32, Vec<u8>)>,
}

unsafe extern "C" fn capture_sink(context: *mut c_void, offset: u32, data: *const u8, bytes: u32) -> i32 {
    // SAFETY: the fixture owns the sink and borrows the block during this call.
    let sink = unsafe { &mut *context.cast::<CaptureSink>() };
    let block = unsafe { slice::from_raw_parts(data, bytes as usize) };
    sink.offered.push((offset, block.to_vec()));
    sink.status
}

/// 2026-11-30. A capture must retain a block through transport failures
/// and advance its checkpoint only after the whole block is accepted.
#[test]
fn regress_nor_capture_retries_spi_and_keeps_staged_data_on_sink_failure() {
    let mut model = Model::new();
    let model = &raw mut model;
    let bus = NorBus { context: model.cast(), read: Some(transfer) };
    let info = NorInfo { capacity_bytes: 0x12000, ..NorInfo::default() };
    let mut buffer = [0xff; 5];
    let mut capture = MaybeUninit::<NorCapture>::uninit();
    let mut sink = CaptureSink::default();
    let sink = &raw mut sink;
    let sink_context = sink.cast();
    // SAFETY: all callbacks and the capture use separate live storage.
    unsafe {
        assert_eq!(
            ats2851_probe_nor_capture_init(&info, 0x10fff, 13, buffer.as_mut_ptr(), 5, capture.as_mut_ptr()),
            0
        );
        let mut capture = capture.assume_init();
        let step = |capture: &mut NorCapture| {
            ats2851_probe_nor_capture_step(capture, &bus, sink_context, Some(capture_sink))
        };
        (*model).fail = true;
        assert_eq!(step(&mut capture), 2);
        assert!((*sink).offered.is_empty());
        assert_eq!(capture.next, 0x10fff);

        (*model).fail = false;
        assert_eq!(step(&mut capture), 9);
        (*model).fail = true; // Retries of this staged block need no SPI transaction.
        (*sink).status = -1;
        assert_eq!(step(&mut capture), 10);
        assert_eq!(capture.next, 0x10fff);
        (*sink).status = 1;
        assert_eq!(step(&mut capture), 8);
        assert_eq!(capture.next, 0x11004);

        (*model).fail = false;
        assert_eq!(step(&mut capture), 8);
        assert_eq!(step(&mut capture), 0);
        assert_eq!(step(&mut capture), 0);
        assert_eq!(capture.next, 0x1100c);
        assert_eq!(
            (*model).commands,
            [
                (vec![3, 1, 0x0f, 0xff], 5),
                (vec![3, 1, 0x0f, 0xff], 5),
                (vec![3, 1, 0x10, 0x04], 5),
                (vec![3, 1, 0x10, 0x09], 3),
            ]
        );
        assert_eq!(
            (*sink).offered,
            [
                (0x10fff, vec![0x55; 5]),
                (0x10fff, vec![0x55; 5]),
                (0x10fff, vec![0x55; 5]),
                (0x11004, vec![0x55; 5]),
                (0x11009, vec![0x55; 3]),
            ]
        );
    }
}

/// 2026-11-30. A SPI callback can return success without filling the whole
/// destination. A verified capture must keep that block off the sink.
#[test]
fn regress_nor_capture_rejects_matching_short_reads() {
    let mut model = Model::new();
    model.short_array_read = true;
    let model = &raw mut model;
    let bus = NorBus { context: model.cast(), read: Some(transfer) };
    let info = NorInfo { capacity_bytes: 0x200000, ..NorInfo::default() };
    let mut buffer = [0; 300];
    let mut capture = MaybeUninit::<NorCapture>::uninit();
    let mut sink = CaptureSink::default();
    let sink = &raw mut sink;
    let sink_context = sink.cast();
    // SAFETY: all callbacks and the capture use separate live storage.
    unsafe {
        assert_eq!(
            ats2851_probe_nor_capture_init(
                &info,
                0xff80,
                307,
                buffer.as_mut_ptr(),
                300,
                capture.as_mut_ptr()
            ),
            0
        );
        let mut capture = capture.assume_init();
        let step = |capture: &mut NorCapture| {
            ats2851_probe_nor_capture_step_verified(capture, &bus, sink_context, Some(capture_sink))
        };
        assert_eq!(step(&mut capture), 11);
        assert_eq!(capture.next, 0xff80);
        assert!((*sink).offered.is_empty());

        (*model).short_array_read = false;
        (*model).commands.clear();
        assert_eq!(step(&mut capture), 9);
        assert_eq!(capture.next, 0xff80);
        assert_eq!(
            (*model).commands,
            [(vec![3, 0, 0xff, 0x80], 300), (vec![3, 0, 0xff, 0x80], 256), (vec![3, 1, 0, 0x80], 44)]
        );
        (*model).fail = true;
        (*sink).status = 1;
        assert_eq!(step(&mut capture), 8);
        assert_eq!(capture.next, 0x100ac);
        assert_eq!((*model).commands.len(), 3);
        (*model).fail = false;
        assert_eq!(step(&mut capture), 0);
        assert_eq!(capture.next, 0x100b3);
        assert_eq!(
            (*sink).offered,
            [(0xff80, vec![0x55; 300]), (0xff80, vec![0x55; 300]), (0x100ac, vec![0x55; 7])]
        );
    }
}

#[test]
fn nor_capture_preflights_the_entire_range_and_accepts_empty_completion() {
    let mut info = NorInfo { capacity_bytes: 0x0200_0000, ..NorInfo::default() };
    let mut buffer = [0xa5; 4];
    let mut capture = MaybeUninit::<NorCapture>::uninit();
    // SAFETY: the geometry, buffer and cursor have separate live storage.
    unsafe {
        for (offset, bytes) in [(0x00ff_ffff, 2), (u32::MAX - 2, 4)] {
            assert_eq!(
                ats2851_probe_nor_capture_init(
                    &info,
                    offset,
                    bytes,
                    buffer.as_mut_ptr(),
                    4,
                    capture.as_mut_ptr()
                ),
                6
            );
        }
        assert_eq!(buffer, [0xa5; 4]);
        info.address_mode = 2;
        assert_eq!(
            ats2851_probe_nor_capture_init(&info, 0, 4, buffer.as_mut_ptr(), 4, capture.as_mut_ptr()),
            7
        );
        info.address_mode = 0;
        assert_eq!(
            ats2851_probe_nor_capture_init(
                &info,
                0x0100_0000,
                0,
                buffer.as_mut_ptr(),
                4,
                capture.as_mut_ptr()
            ),
            0
        );
        let mut capture = capture.assume_init();
        let mut sink = CaptureSink::default();
        let bus = NorBus { context: core::ptr::null_mut(), read: None };
        assert_eq!(
            ats2851_probe_nor_capture_step(&mut capture, &bus, (&raw mut sink).cast(), Some(capture_sink)),
            0
        );
        assert!(sink.offered.is_empty());
    }
}

#[derive(Default)]
struct ReferenceDevice {
    writes: Option<usize>,
    status: i32,
    calls: Vec<(u32, u32)>,
}

unsafe extern "C" fn reference_flash_read(
    device: *const c_void,
    offset: u32,
    data: *mut u8,
    bytes: u32,
) -> i32 {
    // SAFETY: the test owns the modeled device and the probe initializes
    // and lends the destination through this callback.
    let device = unsafe { &mut *device.cast_mut().cast::<ReferenceDevice>() };
    let block = unsafe { slice::from_raw_parts_mut(data, bytes as usize) };
    device.calls.push((offset, bytes));
    let count = device.writes.unwrap_or(block.len()).min(block.len());
    for (index, byte) in block[..count].iter_mut().enumerate() {
        *byte = offset.wrapping_add(index as u32) as u8;
    }
    device.status
}

/// 2026-11-30. The reference read wrapper returns zero even for a failed
/// transfer. Reject an unchanged or partially overwritten destination.
#[test]
fn regress_reference_nor_detects_success_with_incomplete_data() {
    let mut device = ReferenceDevice::default();
    let device = &raw mut device;
    let mut binding =
        ReferenceNor { device: device.cast(), read: Some(reference_flash_read), capacity_bytes: 0x1100 };
    let binding = (&raw mut binding).cast();
    let command = [3, 0, 0x10, 0x00];
    let mut buffer = [0; 8];
    // SAFETY: the binding, command and destination are separate and live.
    unsafe {
        for written in [0, 4] {
            (*device).writes = Some(written);
            assert_eq!(
                ats2851_probe_nor_reference_read(binding, command.as_ptr(), 4, buffer.as_mut_ptr(), 8),
                -4
            );
        }
        assert_eq!((*device).calls, [(0x1000, 8); 4]);
        (*device).calls.clear();
        (*device).status = -1;
        assert_eq!(
            ats2851_probe_nor_reference_read(binding, command.as_ptr(), 4, buffer.as_mut_ptr(), 8),
            -3
        );
        assert_eq!((*device).calls, [(0x1000, 8)]);
    }
}

#[test]
fn reference_nor_splits_and_preserves_unaligned_array_reads() {
    let mut device = ReferenceDevice::default();
    let mut binding = ReferenceNor {
        device: (&raw mut device).cast(),
        read: Some(reference_flash_read),
        capacity_bytes: 0x1000000,
    };
    let binding = (&raw mut binding).cast();
    let command = [3, 0xff, 0xfe, 0xfa];
    let mut buffer = [0x12; 265];
    // SAFETY: the binding, command and destination are separate and live.
    unsafe {
        let out = buffer.as_mut_ptr().add(1);
        assert_eq!(ats2851_probe_nor_reference_read(binding, command.as_ptr(), 4, out, 263), -2);
        assert_eq!(ats2851_probe_nor_reference_read(binding, [5; 4].as_ptr(), 4, out, 261), -1);
        assert!(device.calls.is_empty());
        assert_eq!(ats2851_probe_nor_reference_read(binding, command.as_ptr(), 4, out, 261), 0);
    }
    assert_eq!(device.calls, [(0xfffefa, 256), (0xfffefa, 256), (0xfffffa, 5), (0xfffffa, 5)]);
    assert_eq!((buffer[0], &buffer[262..]), (0x12, &[0x12; 3][..]));
    assert!(buffer[1..262].iter().enumerate().all(|(index, &byte)| byte == (0xfa + index) as u8));
}
