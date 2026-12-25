//! Portable Bluetooth module loop with a legacy host UART and an HCI controller.

use orpheus_bt::frame::{CommandFrame, MAX_RX_PARAMS, MAX_TX_FRAME};
use orpheus_bt::responder::Responder;

use crate::PROTOTYPE_IDENTITY;
use crate::avdtp::Endpoint;
pub use crate::classic::Capture;
use crate::classic::native::{Native, Receive, ReceiveError, Transmit};
use crate::classic::transport::RtpSeed;
use crate::classic::{Classic, UART_POLL_BYTES, media_endpoint};

const UART_BATCH_BYTES: usize = 1024;
const _: () = assert!(UART_POLL_BYTES <= UART_BATCH_BYTES);

/// One complete module-to-player UART frame, including framing and checksum.
pub type UartSender = crate::ByteSender<{ MAX_RX_PARAMS + 5 }>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HciSend {
    Accepted,
    Busy,
    Fault,
}

impl HciSend {
    pub const fn from_callback_status(status: i32) -> Self {
        match status {
            ..0 => Self::Fault,
            0 => Self::Busy,
            _ => Self::Accepted,
        }
    }
}

pub trait Output {
    /// Return true after copying or delivering the complete UART frame.
    /// Return false without consuming any bytes if TX is busy.
    fn uart(&mut self, frame: &[u8]) -> bool;

    /// Return true once the adapter owns the complete HCI packet. Return
    /// false without consuming any bytes so the module can retry it.
    fn hci(&mut self, packet: Transmit<'_>) -> bool;

    /// An adapter that can lose transport ownership reports `Fault` to
    /// require controller reset before the module sends another packet.
    fn send_hci(&mut self, packet: Transmit<'_>) -> HciSend {
        if self.hci(packet) { HciSend::Accepted } else { HciSend::Busy }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UartError {
    /// The responder exceeded its staging budget. The adapter must reset the
    /// module before continuing the UART session.
    Overflow,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Session {
    InitialBoot,
    Restarting,
    Ready,
}

struct Batch<const N: usize> {
    bytes: [u8; N],
    next: usize,
    len: usize,
    overflow: bool,
}

impl<const N: usize> Batch<N> {
    const fn new() -> Self {
        Self { bytes: [0; N], next: 0, len: 0, overflow: false }
    }

    fn clear(&mut self) {
        self.next = 0;
        self.len = 0;
        self.overflow = false;
    }

    fn push(&mut self, head: &[u8], body: &[u8]) {
        let size = head.len() + body.len();
        let end = self.len + 1 + size;
        let Ok(size) = u8::try_from(size) else {
            self.overflow = true;
            return;
        };
        let Some(record) = self.bytes.get_mut(self.len..end) else {
            self.overflow = true;
            return;
        };
        record[0] = size;
        let (prefix, bytes) = record[1..].split_at_mut(head.len());
        prefix.copy_from_slice(head);
        bytes.copy_from_slice(body);
        self.len = end;
    }

    fn front(&self) -> Option<&[u8]> {
        let (&size, data) = self.bytes[self.next..self.len].split_first()?;
        Some(&data[..usize::from(size)])
    }

    fn pop(&mut self) {
        self.next += 1 + usize::from(self.bytes[self.next]);
        if self.next == self.len {
            self.next = 0;
            self.len = 0;
        }
    }

    fn reserve(&mut self, bytes: usize) -> bool {
        if self.free() < bytes {
            return false;
        }
        if N - self.len < bytes {
            self.bytes.copy_within(self.next..self.len, 0);
            self.len -= self.next;
            self.next = 0;
        }
        true
    }

    fn free(&self) -> usize {
        N - (self.len - self.next)
    }
}

/// Firmware state shared by the virtual peer and a board's UART, controller,
/// clock and PCM adapters. Keep one instance across poll calls.
pub struct Module {
    responder: Responder<Classic<Native>>,
    // One decoder push can recover multiple commands from a rejected frame.
    // Its output fits in one wire frame's worth of bytes when packed as
    // length, ID and parameters.
    commands: Batch<MAX_TX_FRAME>,
    uart: Batch<UART_BATCH_BYTES>,
    session: Session,
}

impl Module {
    /// Validate the endpoint and construct the module, including in static
    /// storage. Supply a fresh RTP seed from the platform for this boot.
    pub const fn new(endpoint: Endpoint, sdp_mtu: u16, seed: RtpSeed) -> Option<Self> {
        let endpoint = media_endpoint(endpoint);
        let Some(audio_signaling) = crate::avdtp::Source::new(endpoint) else { return None };
        let Some(radio) = Native::new(sdp_mtu, seed) else { return None };
        let backend = Classic::with_source(radio, endpoint, audio_signaling);
        Some(Self {
            responder: Responder::new(PROTOTYPE_IDENTITY, backend),
            commands: Batch::new(),
            uart: Batch::new(),
            session: Session::InitialBoot,
        })
    }

    pub fn radio_mut(&mut self) -> &mut Native {
        self.responder.backend_mut().radio_mut()
    }

    /// Transfer the last advertised HCI command credits from a previous host
    /// that has no outstanding commands. Call once on a freshly initialized
    /// module, before polling or delivering newer HCI credit events. Zero
    /// waits for a controller credit grant or the startup timeout.
    pub fn adopt_startup_command_credits(&mut self, credits: u8) -> bool {
        self.radio_mut().adopt_startup_command_credits(credits)
    }

    pub(crate) fn radio(&self) -> &Native {
        self.responder.backend().radio()
    }

    /// Hold the successful UART shutdown reply while bonds await a save,
    /// within the existing shutdown deadline. The loader owns the save.
    pub fn set_shutdown_bond_flush(&mut self, enabled: bool) {
        self.responder.backend_mut().set_shutdown_bond_flush(enabled);
    }

    /// Earliest armed protocol timeout in the monotonic time used by `poll`.
    /// Query after a poll. Device interrupts and immediate service still
    /// wake the caller independently of this deadline.
    #[must_use]
    pub fn next_protocol_deadline(&self) -> Option<u64> {
        self.next_deadline(self.uart_ready())
    }

    /// Deadline that a foreground poll can service. Profile timers need
    /// room for their UART replies. UART wakeups or periodic polls can
    /// resume them once the output drains.
    #[must_use]
    pub fn next_wakeup_deadline(&self) -> Option<u64> {
        self.next_deadline(self.uart_ready() && self.uart.free() >= UART_POLL_BYTES)
    }

    #[inline(never)]
    fn next_deadline(&self, profiles_ready: bool) -> Option<u64> {
        let backend = self.responder.backend();
        if backend.radio().requires_reset() {
            return None;
        }
        let profiles = if profiles_ready { backend.next_deadline() } else { None };
        crate::timer::earliest_deadline(&[profiles, backend.radio().next_deadline()])
    }

    pub(crate) fn uart_ready(&self) -> bool {
        self.session == Session::Ready
    }

    pub(crate) fn has_uart_work(&self) -> bool {
        let backend = self.responder.backend();
        self.commands.next != self.commands.len
            || self.uart.next != self.uart.len
            || (backend.can_service_events() && backend.radio().has_pending_events())
    }

    pub(crate) fn has_profile_work(&self) -> bool {
        let backend = self.responder.backend();
        backend.radio().has_input_work()
            || (self.session == Session::Ready
                && self.uart.free() >= UART_POLL_BYTES
                && backend.can_service_events()
                && backend.radio().has_pending_events())
    }

    /// Configure a fresh boot state before any I/O.
    /// Returns false if the source cannot support this sample rate or the
    /// initial UART Ready has already been accepted.
    #[must_use]
    pub fn configure_boot(&mut self, sample_rate: u32, seed: RtpSeed) -> bool {
        if self.session != Session::InitialBoot {
            return false;
        }
        let backend = self.responder.backend_mut();
        if !backend.set_boot_sample_rate(sample_rate) {
            return false;
        }
        backend.radio_mut().set_boot_seed(seed);
        true
    }

    /// Restart in place after the board resets the controller and discards
    /// its old HCI packets and PCM. Finish an old UART frame already on the
    /// wire or establish a new UART frame boundary before clearing TX.
    /// This preserves the RAM bond table and starts a new controller and
    /// UART session. Supply a fresh RTP seed and keep the same clock.
    pub fn restart_after_controller_reset(&mut self, now: u64, seed: RtpSeed) {
        self.responder.reset_session();
        let backend = self.responder.backend_mut();
        backend.restart_profiles();
        backend.radio_mut().restart(now, seed);
        self.commands.clear();
        self.uart.clear();
        self.session = Session::Restarting;
    }

    /// Return the number of accepted input bytes. The caller retains the
    /// suffix for retry when the UART cannot accept more response frames.
    /// On a cold boot, accept input only after Ready has been queued.
    /// During a restart, discard bytes until the new Ready frame is accepted.
    // Keep one implementation for both loader transports under LTO.
    #[inline(never)]
    pub fn receive_uart(
        &mut self,
        now: u64,
        bytes: &[u8],
        output: &mut dyn Output,
    ) -> Result<usize, UartError> {
        self.radio_mut().set_time(now);
        match self.session {
            Session::InitialBoot => return Ok(0),
            Session::Restarting => return Ok(bytes.len()),
            Session::Ready => {}
        }
        if !self.dispatch_uart(output)? {
            return Ok(0);
        }
        for (index, &byte) in bytes.iter().enumerate() {
            self.responder.decode_byte(byte, &mut |frame| {
                self.commands.push(&[frame.id], frame.params());
            });
            if !self.dispatch_uart(output)? {
                return Ok(index + 1);
            }
        }
        Ok(bytes.len())
    }

    pub fn receive_hci(&mut self, now: u64, packet: Receive<'_>) -> Result<(), ReceiveError> {
        let radio = self.radio_mut();
        radio.set_time(now);
        radio.receive(packet)
    }

    /// Mark a lost controller transport as requiring an external reset.
    /// This closes the media path immediately.
    pub fn lose_controller_transport(&mut self) {
        let radio = self.radio_mut();
        if !radio.requires_reset() {
            radio.controller_fault(crate::classic::native::Failure::Controller);
        }
    }

    /// Latest delay reported by the sink for the current AVDTP stream, in
    /// tenths of a millisecond. Read after polling controller events. This
    /// covers the sink's playback pipeline and excludes source buffering.
    #[must_use]
    pub fn sink_delay_tenths_ms(&self) -> Option<u16> {
        let backend = self.responder.backend();
        if !backend.radio().signaling_open() {
            return None;
        }
        backend.sink_delay_tenths_ms()
    }

    /// The format and interval to use when starting capture. Poll pending
    /// input before this check. Stop capture when it returns `None` and
    /// discard blocks from older intervals. Use a capture only with the
    /// module that issued it. A controller restart ends the old interval.
    #[must_use]
    pub fn capture(&self) -> Option<Capture> {
        let backend = self.responder.backend();
        if self.session != Session::Ready
            || self.commands.overflow
            || self.uart.overflow
            || !backend.radio().media_open()
        {
            return None;
        }
        backend.capture()
    }

    /// Queue PCM from a DMA block tagged when the transfer began.
    /// `None` means discard the block. `Some(count)` is the number of
    /// accepted samples across all channels. Retain any suffix with the
    /// same capture interval for retry, including when the queue is full.
    #[must_use]
    pub fn submit_capture(&mut self, capture: Capture, pcm: &[i16]) -> Option<usize> {
        (self.capture() == Some(capture)).then(|| self.responder.backend_mut().push_pcm(pcm))
    }

    /// Report missing sample frames per channel from the active interval.
    /// Count frames lost or dropped by the board adapter, excluding PCM
    /// already submitted to the module. Report the gap before submitting later PCM.
    /// A positive gap drops the queued capture backlog and starts a new
    /// interval. Use the returned interval for new DMA and discard old
    /// blocks and retries. An obsolete or inactive interval returns `None`.
    /// Zero missing frames leaves an active interval unchanged.
    #[must_use]
    pub fn report_capture_gap(&mut self, capture: Capture, missing_frames: u32) -> Option<Capture> {
        if self.capture() != Some(capture) {
            return None;
        }
        if missing_frames != 0 {
            self.responder.backend_mut().discard_audio_with_gap(missing_frames);
        }
        self.capture()
    }

    /// Queue PCM produced synchronously for the current interval.
    /// Deferred inputs must use [`Self::submit_capture`] with their original interval.
    #[must_use]
    pub fn push_pcm(&mut self, pcm: &[i16]) -> usize {
        if self.capture().is_none() {
            return 0;
        }
        self.responder.backend_mut().push_pcm(pcm)
    }

    /// Call even on idle transports to advance deadlines and transmit work.
    /// HCI still advances while a UART response waits for the board's TX.
    // Keep one implementation for both loader transports under LTO.
    #[inline(never)]
    pub fn poll(&mut self, now: u64, output: &mut dyn Output) -> Result<(), UartError> {
        self.radio_mut().set_time(now);
        if self.poll_hci(output) {
            return Ok(());
        }
        let controller_ready = self.radio_mut().local_addr().is_some();
        let uart = self.poll_uart(controller_ready, output);
        // Pending events can include a peer Suspend or the loss of the link.
        if self.session == Session::Ready
            && matches!(uart, Ok(false))
            && !self.radio_mut().has_pending_events()
        {
            self.responder.backend_mut().pump_pcm();
        }
        self.poll_hci(output);
        uart.map(|_| ())
    }

    // Poll both before and after UART processing with one HCI implementation.
    #[inline(never)]
    fn poll_hci(&mut self, output: &mut dyn Output) -> bool {
        let mut faulted = false;
        self.radio_mut().poll(|packet| {
            if faulted {
                return false;
            }
            let sent = output.send_hci(packet);
            faulted = sent == HciSend::Fault;
            sent == HciSend::Accepted
        });
        if faulted {
            self.lose_controller_transport();
        }
        faulted
    }

    fn dispatch_uart(&mut self, output: &mut dyn Output) -> Result<bool, UartError> {
        if !self.flush_uart(output)? {
            return Ok(false);
        }
        while let Some((&id, params)) = self.commands.front().and_then(<[u8]>::split_first) {
            let command = CommandFrame::new(id, params);
            self.commands.pop();
            self.responder.dispatch(&command, &mut |frame| self.uart.push(&[], frame));
            if !self.flush_uart(output)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn poll_uart(&mut self, controller_ready: bool, output: &mut dyn Output) -> Result<bool, UartError> {
        // An established profile can process peer signaling independently
        // of TX as long as its UART reports can follow the deferred reply.
        if !self.dispatch_uart(output)?
            && (self.session != Session::Ready || !self.uart.reserve(UART_POLL_BYTES))
        {
            return Ok(false);
        }
        if self.session != Session::Ready && controller_ready {
            let mut announced = false;
            self.responder.ready(&mut |frame| announced = output.uart(frame));
            if !announced {
                return Ok(false);
            }
            self.session = Session::Ready;
        }
        self.responder.poll(&mut |frame| self.uart.push(&[], frame));
        self.flush_uart(output)?;
        Ok(true)
    }

    fn flush_uart(&mut self, output: &mut dyn Output) -> Result<bool, UartError> {
        if self.commands.overflow || self.uart.overflow {
            return Err(UartError::Overflow);
        }
        while let Some(frame) = self.uart.front() {
            if !output.uart(frame) {
                return Ok(false);
            }
            self.uart.pop();
        }
        Ok(true)
    }
}
