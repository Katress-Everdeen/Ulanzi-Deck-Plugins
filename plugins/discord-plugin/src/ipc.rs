//! Discord IPC frame codec.
//!
//! Each frame on the wire:
//!   [opcode : u32 LE] [length : u32 LE] [JSON bytes …]
//!
//! Opcodes
//! ───────
//!   0  HANDSHAKE  – sent once by the client to open the session
//!   1  FRAME      – all standard RPC commands and events
//!   2  CLOSE      – either side wants to close
//!   3  PING
//!   4  PONG

pub const OP_HANDSHAKE: u32 = 0;
pub const OP_FRAME: u32 = 1;
pub const OP_CLOSE: u32 = 2;
pub const OP_PING: u32 = 3;
pub const OP_PONG: u32 = 4;

/// Encode a frame ready to send over the socket.
pub fn encode_frame(opcode: u32, body: &serde_json::Value) -> Vec<u8> {
    let json = serde_json::to_vec(body).unwrap_or_default();
    let mut out = Vec::with_capacity(8 + json.len());
    out.extend_from_slice(&opcode.to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&json);
    out
}

/// Streaming frame parser.
///
/// Feed incoming bytes with [`FrameParser::feed`], then call
/// [`FrameParser::next_frame`] in a loop until it returns `None`.
#[derive(Default)]
pub struct FrameParser {
    buf: Vec<u8>,
}

impl FrameParser {
    /// Append bytes received from the socket.
    pub fn feed(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Return the next complete `(opcode, body)` frame, or `None` when more
    /// bytes are needed.  Advances the internal buffer past the returned frame.
    pub fn next_frame(&mut self) -> Option<(u32, serde_json::Value)> {
        // Need at least the 8-byte header.
        if self.buf.len() < 8 {
            return None;
        }

        let opcode = u32::from_le_bytes(self.buf[0..4].try_into().ok()?);
        let length = u32::from_le_bytes(self.buf[4..8].try_into().ok()?) as usize;

        if self.buf.len() < 8 + length {
            return None;
        }

        let json_bytes = &self.buf[8..8 + length];
        let body: serde_json::Value = if length == 0 {
            serde_json::Value::Null
        } else {
            match serde_json::from_slice(json_bytes) {
                Ok(v) => v,
                Err(_) => serde_json::Value::Null,
            }
        };

        // Consume the frame from the buffer.
        self.buf.drain(0..8 + length);

        Some((opcode, body))
    }
}

// ── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roundtrip(opcode: u32, body: serde_json::Value) -> (u32, serde_json::Value) {
        let bytes = encode_frame(opcode, &body);
        let mut parser = FrameParser::default();
        parser.feed(&bytes);
        parser.next_frame().expect("should decode a complete frame")
    }

    #[test]
    fn handshake_roundtrip() {
        let body = json!({"v": 1, "client_id": "123456789012345678"});
        let (op, got) = roundtrip(OP_HANDSHAKE, body.clone());
        assert_eq!(op, OP_HANDSHAKE);
        assert_eq!(got, body);
    }

    #[test]
    fn frame_roundtrip() {
        let body = json!({"cmd": "AUTHORIZE", "nonce": "abc", "data": {"code": "XYZ"}});
        let (op, got) = roundtrip(OP_FRAME, body.clone());
        assert_eq!(op, OP_FRAME);
        assert_eq!(got, body);
    }

    #[test]
    fn ping_pong_empty() {
        // PING/PONG often have no JSON body — encode Null, expect Null back.
        let bytes = encode_frame(OP_PING, &serde_json::Value::Null);
        let mut p = FrameParser::default();
        p.feed(&bytes);
        let (op, body) = p.next_frame().unwrap();
        assert_eq!(op, OP_PING);
        assert_eq!(body, serde_json::Value::Null);
    }

    #[test]
    fn fragmented_delivery() {
        let body = json!({"cmd": "DISPATCH", "evt": "READY"});
        let bytes = encode_frame(OP_FRAME, &body);

        let mut p = FrameParser::default();

        // Feed first half — no frame yet.
        let mid = bytes.len() / 2;
        p.feed(&bytes[..mid]);
        assert!(p.next_frame().is_none(), "incomplete frame must not parse");

        // Feed second half — now we get the frame.
        p.feed(&bytes[mid..]);
        let (op, got) = p.next_frame().expect("second feed completes the frame");
        assert_eq!(op, OP_FRAME);
        assert_eq!(got, body);
    }

    #[test]
    fn two_frames_in_one_feed() {
        let f1 = encode_frame(OP_FRAME, &json!({"cmd": "A"}));
        let f2 = encode_frame(OP_FRAME, &json!({"cmd": "B"}));
        let combined = [f1, f2].concat();

        let mut p = FrameParser::default();
        p.feed(&combined);

        let (_, b1) = p.next_frame().unwrap();
        let (_, b2) = p.next_frame().unwrap();
        assert_eq!(b1["cmd"], "A");
        assert_eq!(b2["cmd"], "B");
        assert!(p.next_frame().is_none());
    }

    #[test]
    fn byte_level_header_encoding() {
        // Verify the actual wire bytes for a known payload.
        // Payload: opcode=1, body={"v":1} (7 bytes)
        let bytes = encode_frame(OP_FRAME, &json!({"v": 1}));
        // First 4 bytes = opcode 1 in LE
        assert_eq!(&bytes[0..4], &[1, 0, 0, 0]);
        // Next 4 bytes = length in LE
        let length = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        assert_eq!(length, bytes.len() - 8);
    }
}
