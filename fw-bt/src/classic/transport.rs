//! Boundary between the media source and its Classic Bluetooth transport.

use orpheus_bt::proto::Addr;

/// Correlates asynchronous completions with a request. Copy the token from
/// the request into every event for it, including failures and late events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token(pub(crate) u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Signaling,
    Media,
    Control,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct RtpSeed {
    pub sequence: u16,
    pub timestamp: u32,
    pub ssrc: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request<'a> {
    Inquiry(Token),
    CancelInquiry(Token),
    RemoteName {
        token: Token,
        addr: Addr,
    },
    /// Open AVDTP signaling for the sink. The transport owns authentication,
    /// encryption, service discovery and any link-key storage.
    Connect {
        token: Token,
        addr: Addr,
    },
    Disconnect(Token),
    OpenMedia(Token),
    /// A peer accepted in the AVDTP Open procedure will open the media channel.
    AwaitMedia(Token),
    CloseMedia(Token),
    OpenControl(Token),
    CloseControl(Token),
    Send {
        token: Token,
        channel: Channel,
        bytes: &'a [u8],
    },
    Forget(Option<Addr>),
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'a> {
    InquiryResult {
        token: Token,
        addr: Addr,
        cod: [u8; 3],
        name: &'a [u8],
    },
    InquiryComplete(Token),
    RemoteName {
        token: Token,
        name: &'a [u8],
    },
    SignalingOpened {
        token: Token,
        avdtp_13: bool,
    },
    MediaOpened {
        token: Token,
        peer_mtu: usize,
        seed: RtpSeed,
    },
    /// The transport retired any unstarted packet using the previous MTU.
    MediaMtuChanged {
        token: Token,
        peer_mtu: usize,
        discarded: bool,
    },
    MediaClosed(Token),
    ControlOpened {
        token: Token,
        peer_mtu: usize,
    },
    ControlClosed(Token),
    /// The connection has failed before setup or is now fully closed.
    LinkClosed(Token),
    Sdu {
        token: Token,
        channel: Channel,
        bytes: &'a [u8],
    },
    ShutdownComplete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// This request was not queued and may be retried.
    Busy,
    /// The transport cannot carry out this request.
    Failed,
}

#[derive(Clone, Copy)]
pub struct Bond<'a> {
    pub addr: Addr,
    pub name: &'a [u8],
}

pub trait Radio {
    fn now_ms(&self) -> u64;

    /// Accept or reject the complete request. An accepted SDU is copied by
    /// the transport, with order preserved within each channel. Reserve
    /// queue room for signaling and control while the media queue fills.
    /// Inquiry, name, channel open/close and shutdown requests complete
    /// asynchronously. A rejected request produces no later success event.
    fn request(&mut self, request: Request<'_>) -> Result<(), Error>;

    /// Discard the unsent suffix of the media queue on pause or close.
    /// Return the number of previously accepted SDUs discarded before any
    /// fragment was sent. A partially sent SDU keeps its sequence number.
    fn discard_media(&mut self, _token: Token) -> usize {
        0
    }

    /// Report the current transmit limit if the transport supports live
    /// AVCTP reconfiguration. Read it before serializing any new reply.
    fn control_mtu(&self, _token: Token) -> Option<u16> {
        None
    }

    /// Deliver an event, copying borrowed data into `buffer`. If an incoming
    /// name or SDU is too large, resolve it in the transport without truncating
    /// a protocol packet. The supplied storage fits the supported profiles.
    fn next_event<'a>(&mut self, buffer: &'a mut [u8]) -> Option<Event<'a>>;

    /// Return a contiguous snapshot of bonds, with the freshest entries first.
    fn bond(&self, index: usize) -> Option<Bond<'_>>;

    /// Whether orderly shutdown can still flush changes to persistent bonds.
    fn bonds_pending(&self) -> bool {
        false
    }
}
