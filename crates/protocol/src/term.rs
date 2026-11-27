//! Binary terminal frames.
//!
//! On the agent↔hub socket, terminal bytes are multiplexed by session:
//! `[session: u32 big-endian][payload...]`. The phone↔hub terminal socket carries
//! one session, so it sends raw payload bytes with no prefix.

use crate::messages::SessionId;

const HEADER_LEN: usize = 4;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FrameError {
    #[error("terminal frame shorter than its {HEADER_LEN}-byte header")]
    TooShort,
}

/// Prefix `payload` with its session id.
pub fn encode(session: SessionId, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&session.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Split a frame into its session id and payload.
pub fn decode(frame: &[u8]) -> Result<(SessionId, &[u8]), FrameError> {
    let (head, payload) = frame.split_at_checked(HEADER_LEN).ok_or(FrameError::TooShort)?;
    let session = SessionId::from_be_bytes(head.try_into().expect("header is 4 bytes"));
    Ok((session, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let f = encode(0xDEAD_BEEF, b"ls -la\r");
        assert_eq!(decode(&f), Ok((0xDEAD_BEEF, &b"ls -la\r"[..])));
    }

    #[test]
    fn empty_payload_ok() {
        assert_eq!(decode(&encode(3, b"")), Ok((3, &b""[..])));
    }

    #[test]
    fn short_frame_rejected() {
        assert_eq!(decode(&[0, 1]), Err(FrameError::TooShort));
    }
}
