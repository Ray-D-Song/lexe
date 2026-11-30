// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    io,
    time::{Duration, Instant},
};

use tracing::warn;

const INITIAL_BACKOFF_MS: u64 = 5;
const MAX_BACKOFF_MS: u64 = 100;
const WARN_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptErrorAction {
    /// Per-connection transient error before user space acquired the socket; ignore and continue.
    IgnoreAndContinue,
    /// Process/system resource exhaustion (e.g. EMFILE/ENFILE); back off briefly so active fds can close.
    BackoffAndRetry,
    /// Listener descriptor itself is invalid or unrecoverable; stop accepting.
    Fatal,
}

/// Classify a `listener.accept()` error so transient connection aborts and fd exhaustion
/// do not crash the server accept loop.
pub fn classify_accept_error(err: &io::Error) -> AcceptErrorAction {
    match err.kind() {
        io::ErrorKind::ConnectionAborted
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::Interrupted => return AcceptErrorAction::IgnoreAndContinue,
        io::ErrorKind::WouldBlock | io::ErrorKind::OutOfMemory => {
            return AcceptErrorAction::BackoffAndRetry;
        },
        _ => {},
    }

    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        match code {
            libc::ECONNABORTED
            | libc::ECONNRESET
            | libc::EPIPE
            | libc::EINTR
            | libc::EPROTO
            | libc::ENETDOWN
            | libc::ENOTCONN
            | libc::EHOSTDOWN
            | libc::EHOSTUNREACH
            | libc::ENETUNREACH => return AcceptErrorAction::IgnoreAndContinue,
            libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM | libc::EAGAIN => {
                return AcceptErrorAction::BackoffAndRetry;
            },
            _ => {},
        }
    }

    #[cfg(windows)]
    if let Some(code) = err.raw_os_error() {
        // WSAECONNRESET (10054), WSAECONNABORTED (10053), WSAEINTR (10004), WSAEMFILE (10024), WSAENOBUFS (10055)
        match code {
            10004 | 10053 | 10054 => return AcceptErrorAction::IgnoreAndContinue,
            10024 | 10055 => return AcceptErrorAction::BackoffAndRetry,
            _ => {},
        }
    }

    AcceptErrorAction::Fatal
}

/// Exponential backoff state for `EMFILE`/`ENFILE` `accept()` recovery with rate-limited warning logs.
#[derive(Debug)]
pub struct AcceptBackoff {
    delay_ms: u64,
    last_warn: Option<Instant>,
}

impl Default for AcceptBackoff {
    fn default() -> Self {
        Self::new()
    }
}

impl AcceptBackoff {
    pub fn new() -> Self {
        Self {
            delay_ms: INITIAL_BACKOFF_MS,
            last_warn: None,
        }
    }

    pub fn reset(&mut self) {
        self.delay_ms = INITIAL_BACKOFF_MS;
    }

    pub fn next_delay(&mut self, scope: &str, err: &io::Error) -> Duration {
        let now = Instant::now();
        let should_warn = self
            .last_warn
            .is_none_or(|prev| now.duration_since(prev) >= WARN_INTERVAL);
        if should_warn {
            self.last_warn = Some(now);
            warn!(
                scope,
                raw_os_error = err.raw_os_error(),
                kind = ?err.kind(),
                backoff_ms = self.delay_ms,
                "accept() resource exhaustion; backing off without exiting listener: {err}"
            );
        }
        let dur = Duration::from_millis(self.delay_ms);
        self.delay_ms = (self.delay_ms.saturating_mul(2)).min(MAX_BACKOFF_MS);
        dur
    }
}

pub fn warn_accept_fatal(scope: &str, err: &io::Error) {
    warn!(
        scope,
        raw_os_error = err.raw_os_error(),
        kind = ?err.kind(),
        "fatal accept() error; stopping listener: {err}"
    );
}

pub fn warn_connection_init(scope: &str, detail: &str) {
    warn!(scope, "failed to initialize accepted connection: {detail}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_transient_and_exhaustion_errors() {
        assert_eq!(
            classify_accept_error(&io::Error::from(io::ErrorKind::ConnectionAborted)),
            AcceptErrorAction::IgnoreAndContinue
        );
        assert_eq!(
            classify_accept_error(&io::Error::from(io::ErrorKind::ConnectionReset)),
            AcceptErrorAction::IgnoreAndContinue
        );
        #[cfg(unix)]
        {
            assert_eq!(
                classify_accept_error(&io::Error::from_raw_os_error(libc::EMFILE)),
                AcceptErrorAction::BackoffAndRetry
            );
            assert_eq!(
                classify_accept_error(&io::Error::from_raw_os_error(libc::ENFILE)),
                AcceptErrorAction::BackoffAndRetry
            );
            assert_eq!(
                classify_accept_error(&io::Error::from_raw_os_error(libc::EBADF)),
                AcceptErrorAction::Fatal
            );
        }
    }

    #[test]
    fn backoff_scales_and_resets() {
        let mut backoff = AcceptBackoff::new();
        let err = io::Error::from(io::ErrorKind::OutOfMemory);
        assert_eq!(backoff.next_delay("test", &err), Duration::from_millis(5));
        assert_eq!(backoff.next_delay("test", &err), Duration::from_millis(10));
        assert_eq!(backoff.next_delay("test", &err), Duration::from_millis(20));
        assert_eq!(backoff.next_delay("test", &err), Duration::from_millis(40));
        assert_eq!(backoff.next_delay("test", &err), Duration::from_millis(80));
        assert_eq!(backoff.next_delay("test", &err), Duration::from_millis(100));
        backoff.reset();
        assert_eq!(backoff.next_delay("test", &err), Duration::from_millis(5));
    }
}
