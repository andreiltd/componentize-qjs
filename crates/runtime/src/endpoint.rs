//! Stream/future endpoint ownership and copy-state transitions.

use crate::abi::CopyResult;

/// A rejected endpoint operation, translated to a JS error at the binding boundary.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EndpointError {
    /// Another operation has already used or reserved this endpoint.
    NotIdle(&'static str),
    /// The endpoint belongs to a different WIT stream/future type.
    WrongType(&'static str),
    /// An outstanding operation must settle or be cancelled before disposal.
    InFlight(&'static str),
    /// A future's write must settle before disposal, even if it has been cancelled.
    WriteInFlight,
    /// Only a pending, not-yet-cancelled operation can be cancelled.
    NotCancellable(&'static str),
    /// Ownership has already been transferred or released.
    Dropped,
}

/// The lifecycle of a copy operation, independent of JS and host handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopyState {
    Idle,
    Copying,
    Cancelling,
    Closing,
    Done,
}

/// Streams are reusable; futures are consumed by their first successful copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CopyKind {
    FutureReader,
    FutureWriter,
    Stream,
}

impl CopyKind {
    /// Describe the endpoint in conversion errors.
    fn label(self) -> &'static str {
        match self {
            Self::FutureReader | Self::FutureWriter => "future",
            Self::Stream => "stream",
        }
    }
}

/// Owns one canonical endpoint handle and validates its lifecycle transitions.
///
/// State transitions never call the host. Disposal returns the owned handle so
/// callers can release their JS class borrow before invoking its destructor.
pub(crate) struct CopyEnd {
    kind: CopyKind,
    type_index: u32,
    handle: Option<u32>,
    state: CopyState,
}

impl CopyEnd {
    /// Create an idle stream endpoint.
    pub(crate) fn new_stream(type_index: u32, handle: u32) -> Self {
        Self {
            kind: CopyKind::Stream,
            type_index,
            handle: Some(handle),
            state: CopyState::Idle,
        }
    }

    /// Create the idle readable end of a future.
    pub(crate) fn new_future_reader(type_index: u32, handle: u32) -> Self {
        Self {
            kind: CopyKind::FutureReader,
            type_index,
            handle: Some(handle),
            state: CopyState::Idle,
        }
    }

    /// Create the idle writable end of a future.
    pub(crate) fn new_future_writer(type_index: u32, handle: u32) -> Self {
        Self {
            kind: CopyKind::FutureWriter,
            type_index,
            handle: Some(handle),
            state: CopyState::Idle,
        }
    }

    /// Return the index into the endpoint's WIT metadata table.
    pub(crate) fn type_index(&self) -> u32 {
        self.type_index
    }

    /// Whether the endpoint has neither been dropped nor transferred.
    pub(crate) fn has_handle(&self) -> bool {
        self.handle.is_some() && self.state != CopyState::Closing
    }

    /// Whether no further values can be copied through this endpoint.
    pub(crate) fn is_closed(&self) -> bool {
        matches!(self.state, CopyState::Closing | CopyState::Done)
    }

    /// Whether an outstanding operation can receive its first cancel request.
    pub(crate) fn can_cancel(&self) -> bool {
        self.state == CopyState::Copying
    }

    /// Validate an idle endpoint and return its handle and WIT type index.
    pub(crate) fn begin_op(&self) -> Result<(u32, u32), EndpointError> {
        if self.state != CopyState::Idle {
            return Err(EndpointError::NotIdle(self.kind.label()));
        }

        let handle = self.handle.ok_or(EndpointError::Dropped)?;
        Ok((handle, self.type_index))
    }

    /// Transfer an endpoint to its exact WIT metadata slot.
    pub(crate) fn begin_transfer(&mut self, type_index: u32) -> Result<u32, EndpointError> {
        self.begin_transfer_if(|index| index == type_index)
    }

    /// Consume an idle endpoint only if the destination accepts its WIT type.
    pub(crate) fn begin_transfer_if(
        &mut self,
        accepts: impl FnOnce(u32) -> bool,
    ) -> Result<u32, EndpointError> {
        if !accepts(self.type_index) {
            return Err(EndpointError::WrongType(self.kind.label()));
        }

        let (handle, _) = self.begin_op()?;
        self.handle = None;
        self.state = CopyState::Done;
        Ok(handle)
    }

    /// Close an endpoint and return its handle exactly once.
    ///
    /// A cancellation in progress keeps the handle. Once it settles, the endpoint is
    /// closed and another call returns the handle. A future's writer stays open instead,
    /// because it still owes a value after a cancelled write.
    pub(crate) fn begin_drop(&mut self) -> Result<Option<u32>, EndpointError> {
        match (self.state, self.kind) {
            (CopyState::Copying | CopyState::Cancelling, CopyKind::FutureWriter) => {
                Err(EndpointError::WriteInFlight)
            }
            (CopyState::Copying, _) => Err(EndpointError::InFlight(self.kind.label())),
            (CopyState::Cancelling | CopyState::Closing, _) => {
                self.state = CopyState::Closing;
                Ok(None)
            }
            (CopyState::Idle | CopyState::Done, _) => {
                self.state = CopyState::Done;
                Ok(self.handle.take())
            }
        }
    }

    /// Start cancelling a pending copy, which retains ownership until it settles.
    ///
    /// Do this before calling the host, since other exports can run while it waits.
    pub(crate) fn begin_cancel(&mut self) -> Result<(u32, u32), EndpointError> {
        if !self.can_cancel() {
            return Err(EndpointError::NotCancellable(self.kind.label()));
        }

        let handle = self.handle.ok_or(EndpointError::Dropped)?;
        self.state = CopyState::Cancelling;
        Ok((handle, self.type_index))
    }

    /// Retain ownership while a copy waits for a host callback.
    pub(crate) fn mark_blocked(&mut self) {
        debug_assert_eq!(self.state, CopyState::Idle);
        self.state = CopyState::Copying;
    }

    /// Finish a copy, permitting retries after cancellation but not after closure.
    pub(crate) fn mark_completed(&mut self, result: CopyResult) {
        debug_assert_ne!(self.state, CopyState::Done);

        if self.state == CopyState::Closing {
            self.state = CopyState::Done;
            return;
        }

        self.state = match (result, self.kind) {
            (CopyResult::Cancelled, _) | (CopyResult::Completed, CopyKind::Stream) => {
                CopyState::Idle
            }
            (CopyResult::Dropped | CopyResult::Completed, _) => CopyState::Done,
        };
    }
}

#[cfg(test)]
mod tests {
    use quickcheck::{Arbitrary, Gen, TestResult, quickcheck};

    use super::*;

    impl Arbitrary for CopyResult {
        /// Generate one of the three settled copy outcomes.
        fn arbitrary(generator: &mut Gen) -> Self {
            *generator
                .choose(&[Self::Completed, Self::Dropped, Self::Cancelled])
                .unwrap()
        }
    }

    quickcheck! {
        /// Exercise immediate, callback, and cancellation completion for both kinds.
        fn completion_transitions(
            future: bool,
            blocked: bool,
            cancelled: bool,
            dropped: bool,
            result: CopyResult
        ) -> TestResult {
            if (cancelled && !blocked) || (dropped && !cancelled) {
                return TestResult::discard();
            }

            let mut end = if future {
                CopyEnd::new_future_reader(3, 7)
            } else {
                CopyEnd::new_stream(3, 7)
            };

            assert_eq!(end.begin_op(), Ok((7, 3)));

            if blocked {
                end.mark_blocked();
                assert!(end.begin_op().is_err());
                assert!(end.begin_drop().is_err());
                assert!(end.begin_transfer(3).is_err());
            }

            if cancelled {
                assert_eq!(end.begin_cancel(), Ok((7, 3)));
                assert!(end.begin_cancel().is_err());
                assert!(end.begin_transfer(3).is_err());
                assert!(end.has_handle());
            }

            if dropped {
                assert_eq!(end.begin_drop(), Ok(None));
                assert_eq!(end.begin_drop(), Ok(None));
                assert!(end.is_closed());
                assert!(!end.has_handle());
            }

            end.mark_completed(result);
            let closed = dropped
                || result == CopyResult::Dropped
                || (future && result == CopyResult::Completed);

            assert_eq!(end.is_closed(), closed);
            assert_eq!(end.begin_op().is_err(), closed);

            assert!(!end.can_cancel());
            assert_eq!(end.begin_drop(), Ok(Some(7)));
            assert_eq!(end.begin_drop(), Ok(None));

            TestResult::passed()
        }
    }

    /// The writer of a future stays open until a write settles, and after a cancelled one.
    #[test]
    fn future_writer_disposal() {
        let mut end = CopyEnd::new_future_writer(3, 7);
        end.mark_blocked();
        assert_eq!(end.begin_drop(), Err(EndpointError::WriteInFlight));

        assert_eq!(end.begin_cancel(), Ok((7, 3)));
        assert_eq!(end.begin_drop(), Err(EndpointError::WriteInFlight));

        end.mark_completed(CopyResult::Cancelled);
        assert_eq!(end.begin_op(), Ok((7, 3)));

        end.mark_completed(CopyResult::Completed);
        assert!(end.begin_op().is_err());
        assert_eq!(end.begin_drop(), Ok(Some(7)));
    }

    /// Failed transfers preserve ownership; successful transfers consume it.
    #[test]
    fn transfer_ownership() {
        let mut end = CopyEnd::new_stream(3, 7);
        assert_eq!(
            end.begin_transfer(4),
            Err(EndpointError::WrongType("stream"))
        );

        assert_eq!(end.begin_op(), Ok((7, 3)));
        assert_eq!(end.begin_transfer(3), Ok(7));

        assert!(!end.has_handle());
        assert!(end.is_closed());
        assert!(end.begin_op().is_err());
        assert_eq!(end.begin_drop(), Ok(None));
    }
}
