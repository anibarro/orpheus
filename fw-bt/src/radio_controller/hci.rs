//! Packet conventions for the AGPTEK reference's controller dispatcher.

use crate::classic::hci::{self, MAX_ACL_PACKET};
use crate::classic::inbox::{CommandReply, Inbox};
use crate::classic::native::Transmit;
use core::num::NonZeroU32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    InvalidPacket,
    UnexpectedStatus(i32),
}

/// Send one packet to the verified controller entry. A declined packet
/// remains with the host. It may wait for the controller to accept it or
/// recover the controller using its existing deadline policy.
pub fn send(packet: Transmit<'_>, dispatch: impl FnOnce(u32, &[u8]) -> i32) -> Result<bool, SendError> {
    let (kind, bytes, declared, max) = match packet {
        Transmit::Command(bytes) => (1, bytes, hci::command_bytes(bytes), usize::from(u8::MAX)),
        Transmit::Acl(bytes) => (2, bytes, hci::acl_bytes(bytes), MAX_ACL_PACKET),
    };
    if declared != Some(bytes.len()) || bytes.len() > max {
        return Err(SendError::InvalidPacket);
    }
    match dispatch(kind, bytes) {
        0 => Ok(true),
        -1 => Ok(false),
        other => Err(SendError::UnexpectedStatus(other)),
    }
}

#[must_use]
pub const fn receive_header_bytes(kind: u32) -> Option<usize> {
    match kind {
        2 => Some(hci::ACL_HEADER),
        4 => Some(2),
        _ => None,
    }
}

/// Return the length of the complete packet from its header and the
/// readable extent supplied by the board for the callback buffer.
#[must_use]
pub fn receive_bytes(kind: u32, header: &[u8], available: usize) -> Option<usize> {
    let bytes = match kind {
        2 => hci::acl_bytes(header),
        4 => hci::event_bytes(header),
        _ => None,
    }?;
    (bytes <= available.min(MAX_ACL_PACKET)).then_some(bytes)
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExchangeProgress {
    pub worker_steps: u32,
    pub dispatch_attempts: u32,
    pub reply_pending: u32,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExchangeError {
    Budget = -1,
    PendingInput = -2,
    Inbox = -3,
    Dispatch = -4,
    Worker = -5,
}

/// Exchange one diagnostic command with exclusive controller and inbox
/// ownership. Refused sends can be retried after a worker step. After
/// acceptance, leave any late reply with the caller if the budget expires.
/// Unrelated packets remain queued. A packet other than a matching terminal
/// reply that fits the buffer is reported as a count beyond that buffer.
/// A consumed terminal reply clears `reply_pending` before validation by
/// the diagnostic report parser.
pub fn exchange(
    inbox: &Inbox,
    command: &[u8; 3],
    reply: &mut [u8],
    budget: NonZeroU32,
    mut dispatch: impl FnMut(u32, &[u8]) -> i32,
    mut worker: impl FnMut() -> i32,
    progress: &mut ExchangeProgress,
) -> Result<usize, ExchangeError> {
    let mut remaining = budget.get();
    progress.reply_pending = 0;
    loop {
        if progress.reply_pending != 0 {
            match inbox
                .take_command_reply([command[0], command[1]], reply)
                .map_err(|_| ExchangeError::Inbox)?
            {
                CommandReply::Empty => {}
                CommandReply::OtherPacket => return Ok(reply.len() + 1),
                CommandReply::Received(count) => {
                    progress.reply_pending = 0;
                    return Ok(count);
                }
            }
        } else {
            if inbox.fault().is_some() {
                return Err(ExchangeError::Inbox);
            }
            if inbox.needs_service() {
                return Err(ExchangeError::PendingInput);
            }
            if remaining != 0 {
                progress.dispatch_attempts = progress.dispatch_attempts.saturating_add(1);
                // A dispatcher fault leaves ownership uncertain. Only
                // an explicit refusal allows another attempt.
                progress.reply_pending = 1;
                if send(Transmit::Command(command), &mut dispatch).map_err(|_| ExchangeError::Dispatch)? {
                    continue;
                }
                progress.reply_pending = 0;
            }
        }
        if remaining == 0 {
            return Err(ExchangeError::Budget);
        }
        remaining -= 1;
        progress.worker_steps = progress.worker_steps.saturating_add(1);
        if !matches!(worker(), 0 | 1) {
            return Err(ExchangeError::Worker);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classic::native::Receive;

    #[test]
    fn preserves_the_dispatchers_acceptance_status() {
        let command = [0x01, 0x10, 0];
        for (status, expected) in [(0, Ok(true)), (-1, Ok(false)), (1, Err(SendError::UnexpectedStatus(1)))] {
            assert_eq!(
                send(Transmit::Command(&command), |kind, bytes| {
                    assert_eq!((kind, bytes), (1, command.as_slice()));
                    status
                }),
                expected
            );
        }
        let acl = [0x0b, 0x20, 1, 0, 0x42];
        assert_eq!(
            send(Transmit::Acl(&acl), |kind, bytes| {
                assert_eq!((kind, bytes), (2, acl.as_slice()));
                0
            }),
            Ok(true)
        );
    }

    #[test]
    fn rejects_a_command_outside_the_reference_length_and_incomplete_packets() {
        let mut largest = [0; 255];
        largest[2] = 252;
        assert_eq!(send(Transmit::Command(&largest), |_, _| 0), Ok(true));
        let mut too_large = [0; 256];
        too_large[2] = 253;
        for packet in
            [Transmit::Command(&too_large), Transmit::Command(&[0, 0]), Transmit::Acl(&[0, 0, 1, 0])]
        {
            assert_eq!(
                send(packet, |_, _| panic!("rejected before dispatch")),
                Err(SendError::InvalidPacket)
            );
        }
    }

    #[test]
    fn bounds_inbound_frames_before_the_inbox_copy() {
        let event = [0x0e, 4];
        assert_eq!(receive_bytes(4, &event, 256), Some(6));
        assert_eq!(receive_bytes(4, &event, 5), None);
        let acl = [0x0b, 0x20, 0xf0, 0x01];
        assert_eq!(receive_bytes(2, &acl, 500), Some(500));
        assert_eq!(receive_bytes(2, &acl[..3], 500), None);
        assert_eq!(receive_bytes(2, &[0, 0, 0, 4], 2048), None);
        assert_eq!(receive_header_bytes(3), None);
    }

    #[test]
    fn diagnostic_budget_never_resends_an_accepted_command() {
        let inbox = Inbox::new();
        let mut reply = [0; 14];
        let mut progress = ExchangeProgress::default();
        let mut dispatched = 0;
        let command = [1, 0x10, 0];
        let budget = NonZeroU32::new(3).unwrap();
        let result = exchange(
            &inbox,
            &command,
            &mut reply,
            budget,
            |kind, bytes| {
                dispatched += 1;
                assert_eq!((kind, bytes), (1, command.as_slice()));
                if dispatched == 1 { -1 } else { 0 }
            },
            || 0,
            &mut progress,
        );
        assert_eq!(result, Err(ExchangeError::Budget));
        assert_eq!(progress, ExchangeProgress { worker_steps: 3, dispatch_attempts: 2, reply_pending: 1 });

        // An unrelated or late controller event stays with the caller if
        // it was already queued before we dispatched a probe command.
        inbox.enqueue(Receive::Event(&[0xff, 0])).unwrap();
        let result = exchange(
            &inbox,
            &command,
            &mut reply,
            budget,
            |_, _| panic!("dispatch with an occupied inbox"),
            || panic!("worker with an occupied inbox"),
            &mut progress,
        );
        assert_eq!(result, Err(ExchangeError::PendingInput));
        assert!(inbox.needs_service());
    }

    /// 2026-11-30. A packet arriving after diagnostic dispatch was removed
    /// from the inbox even when it did not answer the command.
    #[test]
    fn regress_diagnostic_leaves_unrelated_packets_at_the_inbox_head() {
        let complete = Receive::Event(&[0x0e, 4, 1, 1, 0x10, 0]);
        for other in [
            Receive::Acl(&[1, 0x20, 0, 0]),
            Receive::Event(&[0xff, 0]),
            Receive::Event(&[0x0e, 4, 1, 3, 0x10, 0]),
            Receive::Event(&[0x0f, 4, 0, 1, 1, 0x10]),
            Receive::Event(&[0x0e, 13, 1, 1, 0x10, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9]),
        ] {
            let inbox = Inbox::new();
            let mut reply = [0xa5; 14];
            let mut progress = ExchangeProgress::default();
            assert_eq!(
                exchange(
                    &inbox,
                    &[1, 0x10, 0],
                    &mut reply,
                    NonZeroU32::MIN,
                    |_, _| 0,
                    || {
                        inbox.enqueue(other).unwrap();
                        inbox.enqueue(complete).unwrap();
                        0
                    },
                    &mut progress,
                ),
                Ok(15)
            );
            assert_eq!(
                progress,
                ExchangeProgress { dispatch_attempts: 1, worker_steps: 1, reply_pending: 1 }
            );
            assert_eq!(reply, [0xa5; 14]);
            let mut scratch = [0; MAX_ACL_PACKET];
            assert_eq!(inbox.take(&mut scratch), Ok(Some(other)));
            assert_eq!(inbox.take(&mut scratch), Ok(Some(complete)));
        }
    }

    /// 2026-11-30. A short Command Complete was consumed, but the caller
    /// was told to wait for a command that had already completed.
    #[test]
    fn regress_diagnostic_clears_pending_after_a_short_completion() {
        let inbox = Inbox::new();
        let complete = [0x0e, 4, 1, 1, 0x10, 0];
        let mut reply = [0; 14];
        let mut progress = ExchangeProgress::default();
        assert_eq!(
            exchange(
                &inbox,
                &[1, 0x10, 0],
                &mut reply,
                NonZeroU32::MIN,
                |_, _| 0,
                || {
                    inbox.enqueue(Receive::Event(&complete)).unwrap();
                    0
                },
                &mut progress,
            ),
            Ok(complete.len())
        );
        assert_eq!(progress, ExchangeProgress { dispatch_attempts: 1, worker_steps: 1, reply_pending: 0 });
        assert_eq!(&reply[..complete.len()], complete.as_slice());
        assert!(!inbox.needs_service());
    }
}
