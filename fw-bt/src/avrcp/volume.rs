use orpheus_bt::proto::Event;

use crate::timer::deadline_after;

use super::wire::{Vendor, Wire};
use super::{
    ACCEPTED, CHANGED, CONTROL, GET_CAPABILITIES, INTERIM, NOT_IMPLEMENTED, NOTIFY, REGISTER_NOTIFICATION,
    REJECTED, STABLE, STATUS,
};

const SET_ABSOLUTE_VOLUME: u8 = 0x50;
const VOLUME_CHANGED: u8 = 0x0d;
const RESPONSE_TIMEOUT_MS: u32 = 1000;

#[derive(Clone, Copy)]
struct Request {
    label: u8,
    deadline: u64,
}

#[derive(Clone, Copy)]
enum Watch {
    Unsupported,
    Capabilities(Request),
    Interim(Request),
    Registered(u8),
}

impl Watch {
    fn deadline(self) -> Option<u64> {
        match self {
            Self::Capabilities(request) | Self::Interim(request) => Some(request.deadline),
            Self::Unsupported | Self::Registered(_) => None,
        }
    }

    fn label(self) -> Option<u8> {
        match self {
            Self::Unsupported => None,
            Self::Capabilities(req) | Self::Interim(req) => Some(req.label),
            Self::Registered(label) => Some(label),
        }
    }
}

pub(super) struct Volume {
    watch: Watch,
    set: Option<Request>,
    queued: Option<u8>,
    current: Option<u8>,
    read_pending: bool,
    next_label: u8,
}

impl Volume {
    pub const fn new() -> Self {
        Self {
            watch: Watch::Unsupported,
            set: None,
            queued: None,
            current: None,
            read_pending: false,
            next_label: 0,
        }
    }

    pub fn discover(&mut self, now: u64, wire: &mut Wire<'_, impl FnMut(&[u8])>) {
        let request = self.request(now);
        self.watch = Watch::Capabilities(request);
        wire.vendor(request.label, false, STATUS, GET_CAPABILITIES, &[3]);
    }

    pub fn disconnected(&mut self, event: &mut impl FnMut(Event<'static>)) {
        self.unavailable(event);
        self.set = None;
    }

    pub fn read(&mut self, event: &mut impl FnMut(Event<'static>)) {
        if self.current.is_some() || matches!(self.watch, Watch::Unsupported) {
            event(Event::AbsVolume(self.current));
        } else {
            self.read_pending = true;
        }
    }

    pub fn set(&mut self, level: u8, now: u64, wire: Option<Wire<'_, impl FnMut(&[u8])>>) {
        if level <= 127
            && !matches!(self.watch, Watch::Unsupported)
            && let Some(mut wire) = wire
        {
            self.queued = Some(level);
            self.send_queued(now, &mut wire);
        }
    }

    pub(super) fn next_deadline(&self) -> Option<u64> {
        crate::timer::earliest_deadline(&[self.watch.deadline(), self.set.map(|request| request.deadline)])
    }

    pub fn poll(
        &mut self,
        now: u64,
        wire: Option<Wire<'_, impl FnMut(&[u8])>>,
        event: &mut impl FnMut(Event<'static>),
    ) {
        if self.watch.deadline().is_some_and(|deadline| now >= deadline) {
            self.unavailable(event);
        }
        if self.set.is_some_and(|request| now >= request.deadline) {
            self.set = None;
            if let Some(mut wire) = wire {
                self.send_queued(now, &mut wire);
            }
        }
    }

    pub fn response(
        &mut self,
        label: u8,
        response: Option<Vendor<'_>>,
        now: u64,
        wire: &mut Wire<'_, impl FnMut(&[u8])>,
        event: &mut impl FnMut(Event<'static>),
    ) {
        if self.set.is_some_and(|request| request.label == label) {
            match response {
                Some(Vendor { pdu: SET_ABSOLUTE_VOLUME, code: ACCEPTED, params: [level] }) => {
                    self.current = Some(*level & 0x7f);
                    self.answer_pending(event);
                }
                Some(Vendor { pdu: SET_ABSOLUTE_VOLUME, code: REJECTED | NOT_IMPLEMENTED, .. }) | None => {}
                _ => return,
            }
            self.set = None;
            self.send_queued(now, wire);
            return;
        }
        if self.watch.label() != Some(label) {
            return;
        }
        let expected_pdu = if matches!(self.watch, Watch::Capabilities(_)) {
            GET_CAPABILITIES
        } else {
            REGISTER_NOTIFICATION
        };
        let Some(Vendor { pdu, code, params }) = response else {
            self.unavailable(event);
            return;
        };
        if pdu != expected_pdu {
            return;
        }
        if matches!(code, REJECTED | NOT_IMPLEMENTED) {
            self.unavailable(event);
            return;
        }
        match (self.watch, code, params) {
            (Watch::Capabilities(_), STABLE, [3, count, supported @ ..])
                if usize::from(*count) == supported.len() =>
            {
                if supported.contains(&VOLUME_CHANGED) {
                    self.subscribe(now, wire);
                } else {
                    self.unavailable(event);
                }
            }
            (Watch::Interim(_), INTERIM, [VOLUME_CHANGED, level]) => {
                self.watch = Watch::Registered(label);
                self.current = Some(*level & 0x7f);
                self.answer_pending(event);
                self.send_queued(now, wire);
            }
            (Watch::Registered(_), CHANGED, [VOLUME_CHANGED, level]) => {
                let level = *level & 0x7f;
                self.current = Some(level);
                event(Event::SinkVolume(level));
                self.subscribe(now, wire);
            }
            _ => {}
        }
    }

    fn request(&mut self, now: u64) -> Request {
        loop {
            let label = self.next_label;
            self.next_label = (label + 1) & 15;
            if self.watch.label() != Some(label) && !self.set.is_some_and(|request| request.label == label) {
                return Request { label, deadline: deadline_after(now, RESPONSE_TIMEOUT_MS) };
            }
        }
    }

    fn subscribe(&mut self, now: u64, wire: &mut Wire<'_, impl FnMut(&[u8])>) {
        let request = self.request(now);
        self.watch = Watch::Interim(request);
        wire.vendor(request.label, false, NOTIFY, REGISTER_NOTIFICATION, &[VOLUME_CHANGED, 0, 0, 0, 0]);
    }

    fn send_queued(&mut self, now: u64, wire: &mut Wire<'_, impl FnMut(&[u8])>) {
        if self.set.is_some() || self.current.is_none() || matches!(self.watch, Watch::Unsupported) {
            return;
        }
        if let Some(level) = self.queued.take() {
            let request = self.request(now);
            self.set = Some(request);
            wire.vendor(request.label, false, CONTROL, SET_ABSOLUTE_VOLUME, &[level]);
        }
    }

    fn answer_pending(&mut self, event: &mut impl FnMut(Event<'static>)) {
        if core::mem::take(&mut self.read_pending) {
            event(Event::AbsVolume(self.current));
        }
    }

    fn unavailable(&mut self, event: &mut impl FnMut(Event<'static>)) {
        self.watch = Watch::Unsupported;
        self.current = None;
        self.queued = None;
        self.set = None;
        self.answer_pending(event);
    }
}
