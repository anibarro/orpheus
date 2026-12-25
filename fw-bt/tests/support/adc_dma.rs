//! ADC DMA events injected through the RAM loader interface.

use crate::ram_adc::{
    Api, Counts, Io, State, ats2851_module_adc_api, ats2851_module_adc_poll_checked,
    ats2851_module_adc_start_managed,
};
use ats2851_prototype::module::Module;
use core::ffi::c_void;
use core::mem::MaybeUninit;
use core::{ptr, slice};

const CHANNEL: u32 = 3;
const FIRST: u32 = 1 << 19;
const SECOND: u32 = 1 << 3;
const FRAMES: u32 = 256;

#[derive(Default)]
struct Dma {
    control: u32,
    start: u32,
    bytes: u32,
    remaining: u32,
    enabled: u32,
    pending: u32,
    offset: usize,
    fifo: u32,
    digital: u32,
    block_adc_stop: bool,
    block_dma_start: bool,
    block_copy: bool,
}

impl Dma {
    fn read(&self, address: u32) -> u32 {
        match address {
            0xc000_1008 => 1 << 24,
            0xc000_1080 => 0xe003,
            0xc005_1000 => self.digital,
            0xc005_100c => self.fifo,
            0xc001_0000 => self.pending,
            0xc001_0004 => self.enabled,
            0xc001_0400 => self.control,
            0xc001_0404 => self.start,
            0xc001_041c => self.remaining,
            _ => panic!("unmodeled DMA read"),
        }
    }

    fn write(&mut self, address: u32, value: u32) {
        match address {
            0xc005_1000 => {
                if value & 3 != 0 {
                    assert_eq!(self.start, 1, "ADC started before DMA");
                    assert_eq!(self.fifo & 0x8f, 0x8b, "ADC started without FIFO requests");
                }
                if !self.block_adc_stop || value & 3 != 0 {
                    self.digital = value;
                }
            }
            0xc005_100c => {
                if value & 0x81 == 0x81 {
                    assert_eq!(self.start, 1, "FIFO requests enabled before DMA");
                }
                self.fifo = value;
            }
            0xc001_0000 => self.pending &= !value,
            0xc001_0004 => self.enabled = value,
            0xc001_0400 => self.control = value,
            0xc001_0404 => {
                if value == 1 {
                    assert_eq!(self.fifo & 0x8f, 0x0b, "armed DMA before preparing the FIFO");
                    if self.block_dma_start {
                        return;
                    }
                    self.remaining = self.bytes;
                }
                self.start = value;
            }
            0xc001_0408 | 0xc001_0410 => {}
            0xc001_0418 => self.bytes = value,
            _ => panic!("unmodeled DMA write"),
        }
    }
}

unsafe extern "C" fn read(context: *mut c_void, address: u32) -> u32 {
    // SAFETY: the fixture passes a live DMA model to each synchronous callback.
    unsafe { &*context.cast::<Dma>() }.read(address)
}

unsafe extern "C" fn write(context: *mut c_void, address: u32, value: u32) {
    // SAFETY: the fixture passes an exclusive DMA model for the call.
    unsafe { &mut *context.cast::<Dma>() }.write(address, value);
}

unsafe extern "C" fn copy(context: *mut c_void, _half: u32, samples: *mut i16, count: u32) -> i32 {
    // SAFETY: the DMA model and full writable staging buffer are disjoint.
    let dma = unsafe { &mut *context.cast::<Dma>() };
    let staging = unsafe { slice::from_raw_parts_mut(samples, count as usize) };
    if dma.block_copy {
        staging[0] = sample_at(dma.offset);
        return -1;
    }
    for (index, sample) in staging.iter_mut().enumerate() {
        *sample = sample_at(dma.offset + index);
    }
    dma.offset = (dma.offset + staging.len()) & 255;
    0
}

pub struct Fixture {
    api: &'static Api,
    state: MaybeUninit<State>,
    dma: Dma,
}

impl Default for Fixture {
    fn default() -> Self {
        // SAFETY: the API table is static and init receives aligned, exclusive storage.
        let api = unsafe { &*ats2851_module_adc_api() };
        let mut state = MaybeUninit::<State>::uninit();
        assert_eq!(unsafe { (api.init)(state.as_mut_ptr().cast()) }, 0);
        Self { api, state, dma: Dma::default() }
    }
}

impl Fixture {
    fn io(&mut self) -> Io {
        Io {
            context: ptr::from_mut(&mut self.dma).cast(),
            read: Some(read),
            write: Some(write),
            copy_half: None,
        }
    }

    pub fn start(&mut self, module: &Module) -> i32 {
        let io = self.io();
        // SAFETY: both states and the synchronous callback context are live and disjoint.
        unsafe {
            ats2851_module_adc_start_managed(
                self.state.as_mut_ptr().cast(),
                ptr::from_ref(module).cast(),
                CHANNEL,
                0x2000,
                FRAMES,
                3,
                &io,
            )
        }
    }

    pub fn request_stop(&mut self) -> i32 {
        let io = self.io();
        // SAFETY: initialized DMA state and the callback context are live and disjoint.
        unsafe { (self.api.request_stop)(self.state.as_mut_ptr().cast(), &io) }
    }

    pub fn poll(
        &mut self,
        module: &mut Module,
        event: &[u8],
        offset: &mut usize,
    ) -> Result<(i32, Counts), &'static str> {
        let (pending, remaining) = match event {
            b"poll" => (0, self.dma.remaining),
            b"block-stop" => {
                self.dma.block_adc_stop = true;
                (0, self.dma.remaining)
            }
            b"allow-stop" => {
                self.dma.block_adc_stop = false;
                (0, self.dma.remaining)
            }
            b"block-start" => {
                self.dma.block_dma_start = true;
                (0, self.dma.remaining)
            }
            b"allow-start" => {
                self.dma.block_dma_start = false;
                (0, self.dma.remaining)
            }
            b"block-copy" => {
                self.dma.block_copy = true;
                (0, self.dma.remaining)
            }
            b"first" => (FIRST, self.dma.bytes / 2),
            b"second" => (SECOND, self.dma.bytes),
            b"both" => (FIRST | SECOND, self.dma.bytes / 2),
            _ => return Err("invalid DMA event"),
        };
        self.dma.pending |= pending;
        self.dma.remaining = remaining;
        self.dma.offset = *offset;
        let io = self.io();
        let mut counts = Counts::default();
        // SAFETY: both initialized states, callback storage and counts are live and disjoint.
        let code = unsafe {
            ats2851_module_adc_poll_checked(
                self.state.as_mut_ptr().cast(),
                ptr::from_mut(module).cast(),
                &io,
                &mut counts,
                Some(copy),
            )
        };
        *offset = self.dma.offset;
        if code == 4 {
            assert_eq!(self.dma.fifo & 0x81, 0);
            assert_eq!(self.dma.digital & 3, 0);
            assert_eq!(self.dma.start, 0);
        }
        Ok((code, counts))
    }
}

pub fn sample_at(offset: usize) -> i16 {
    ((offset & 255) as i16 - 128) * 100
}
