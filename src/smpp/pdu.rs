//! SMPP 3.4 PDUs ("protocol data units"): reading and writing the bytes.
//!
//! Every PDU starts with a 16-byte header, all big-endian:
//!   command_length (whole PDU, header included) | command_id |
//!   command_status | sequence_number
//! then a body whose layout depends on the command. Text fields are
//! "C-octet strings": bytes ending in a 0 byte.
//!
//! Pure functions only (no sockets), so everything here is unit-tested.

/// Longest PDU we accept (a submit_sm with a 64 KB message_payload is
/// already absurd; this stops a client making us allocate gigabytes).
pub const MAX_PDU: u32 = 70_000;

pub mod command {
    pub const GENERIC_NACK: u32 = 0x8000_0000;
    pub const BIND_RECEIVER: u32 = 0x0000_0001;
    pub const BIND_TRANSMITTER: u32 = 0x0000_0002;
    pub const SUBMIT_SM: u32 = 0x0000_0004;
    pub const DELIVER_SM: u32 = 0x0000_0005;
    pub const UNBIND: u32 = 0x0000_0006;
    pub const BIND_TRANSCEIVER: u32 = 0x0000_0009;
    pub const ENQUIRE_LINK: u32 = 0x0000_0015;
    /// A response's id is the request's with the top bit set.
    pub const RESPONSE: u32 = 0x8000_0000;
}

/// command_status values we use.
pub mod status {
    pub const OK: u32 = 0x00;
    pub const INVALID_MSG_LENGTH: u32 = 0x01;
    pub const INVALID_COMMAND_LENGTH: u32 = 0x02;
    pub const INVALID_COMMAND_ID: u32 = 0x03;
    /// Not bound, or bound the wrong way (a receiver can't submit).
    pub const INCORRECT_BIND_STATUS: u32 = 0x04;
    pub const ALREADY_BOUND: u32 = 0x05;
    pub const SYSTEM_ERROR: u32 = 0x08;
    pub const INVALID_SOURCE: u32 = 0x0A;
    pub const INVALID_DESTINATION: u32 = 0x0B;
    pub const BIND_FAILED: u32 = 0x0D;
    pub const INVALID_PASSWORD: u32 = 0x0E;
    pub const INVALID_SYSTEM_ID: u32 = 0x0F;
    pub const SUBMIT_FAILED: u32 = 0x45;
    pub const THROTTLED: u32 = 0x58;
}

/// Optional parameter tags (TLVs) we use.
pub mod tag {
    pub const RECEIPTED_MESSAGE_ID: u16 = 0x001E;
    pub const MESSAGE_PAYLOAD: u16 = 0x0424;
    pub const MESSAGE_STATE: u16 = 0x0427;
    pub const SC_INTERFACE_VERSION: u16 = 0x0210;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub length: u32,
    pub command_id: u32,
    pub status: u32,
    pub sequence: u32,
}

impl Header {
    /// Reads the 16-byte header.
    pub fn parse(bytes: &[u8; 16]) -> Header {
        let word =
            |i: usize| u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        Header {
            length: word(0),
            command_id: word(4),
            status: word(8),
            sequence: word(12),
        }
    }
}

/// Builds a whole PDU from its parts.
pub fn encode(command_id: u32, status: u32, sequence: u32, body: &[u8]) -> Vec<u8> {
    let length = (16 + body.len()) as u32;
    let mut out = Vec::with_capacity(length as usize);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(&command_id.to_be_bytes());
    out.extend_from_slice(&status.to_be_bytes());
    out.extend_from_slice(&sequence.to_be_bytes());
    out.extend_from_slice(body);
    out
}

/// Reads fields one after another from a body.
pub struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Reader { bytes, at: 0 }
    }

    pub fn u8(&mut self) -> Option<u8> {
        let value = *self.bytes.get(self.at)?;
        self.at += 1;
        Some(value)
    }

    /// A C-octet string of at most `max` bytes including the final 0.
    pub fn cstring(&mut self, max: usize) -> Option<String> {
        let rest = self.bytes.get(self.at..)?;
        let end = rest.iter().take(max).position(|b| *b == 0)?;
        let text = String::from_utf8_lossy(&rest[..end]).into_owned();
        self.at += end + 1;
        Some(text)
    }

    pub fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let slice = self.bytes.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(slice)
    }

    /// What's left: the optional TLVs.
    pub fn tlvs(&mut self) -> Option<Vec<(u16, &'a [u8])>> {
        let mut out = Vec::new();
        while self.at < self.bytes.len() {
            let head = self.take(4)?;
            let tag = u16::from_be_bytes([head[0], head[1]]);
            let len = u16::from_be_bytes([head[2], head[3]]) as usize;
            out.push((tag, self.take(len)?));
        }
        Some(out)
    }
}

/// Writes fields into a body.
#[derive(Default)]
pub struct Writer {
    pub bytes: Vec<u8>,
}

impl Writer {
    pub fn u8(mut self, value: u8) -> Self {
        self.bytes.push(value);
        self
    }

    pub fn cstring(mut self, text: &str) -> Self {
        self.bytes.extend(text.bytes().filter(|b| *b != 0));
        self.bytes.push(0);
        self
    }

    pub fn raw(mut self, bytes: &[u8]) -> Self {
        self.bytes.extend_from_slice(bytes);
        self
    }

    pub fn tlv(mut self, tag: u16, value: &[u8]) -> Self {
        self.bytes.extend_from_slice(&tag.to_be_bytes());
        self.bytes
            .extend_from_slice(&(value.len() as u16).to_be_bytes());
        self.bytes.extend_from_slice(value);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bind {
    pub system_id: String,
    pub password: String,
    pub system_type: String,
    pub interface_version: u8,
}

pub fn parse_bind(body: &[u8]) -> Option<Bind> {
    let mut r = Reader::new(body);
    let system_id = r.cstring(16)?;
    let password = r.cstring(9)?;
    let system_type = r.cstring(13)?;
    let interface_version = r.u8()?;
    // addr_ton, addr_npi, address_range: not used.
    Some(Bind {
        system_id,
        password,
        system_type,
        interface_version,
    })
}

pub fn bind_body(bind: &Bind) -> Vec<u8> {
    Writer::default()
        .cstring(&bind.system_id)
        .cstring(&bind.password)
        .cstring(&bind.system_type)
        .u8(bind.interface_version)
        .u8(0)
        .u8(0)
        .cstring("")
        .bytes
}

/// The fields of a submit_sm (and deliver_sm) we care about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submit {
    pub source_ton: u8,
    pub source: String,
    pub dest_ton: u8,
    pub destination: String,
    pub esm_class: u8,
    pub registered_delivery: u8,
    pub data_coding: u8,
    /// short_message, or the message_payload TLV when that's used instead.
    pub message: Vec<u8>,
}

impl Submit {
    /// UDH present (part of a long message split by the client).
    pub fn has_udh(&self) -> bool {
        self.esm_class & 0x40 != 0
    }

    /// Wants a delivery receipt (final outcome).
    pub fn wants_receipt(&self) -> bool {
        self.registered_delivery & 0x03 != 0
    }
}

pub fn parse_submit(body: &[u8]) -> Option<Submit> {
    let mut r = Reader::new(body);
    let _service_type = r.cstring(6)?;
    let source_ton = r.u8()?;
    let _source_npi = r.u8()?;
    let source = r.cstring(21)?;
    let dest_ton = r.u8()?;
    let _dest_npi = r.u8()?;
    let destination = r.cstring(21)?;
    let esm_class = r.u8()?;
    let _protocol_id = r.u8()?;
    let _priority = r.u8()?;
    let _schedule = r.cstring(17)?;
    let _validity = r.cstring(17)?;
    let registered_delivery = r.u8()?;
    let _replace = r.u8()?;
    let data_coding = r.u8()?;
    let _default_msg_id = r.u8()?;
    let sm_length = r.u8()? as usize;
    let short_message = r.take(sm_length)?.to_vec();
    let payload = r
        .tlvs()?
        .into_iter()
        .find(|(t, _)| *t == tag::MESSAGE_PAYLOAD)
        .map(|(_, v)| v.to_vec());
    let message = match payload {
        Some(payload) if short_message.is_empty() => payload,
        // Both at once is a protocol error.
        Some(_) => return None,
        None => short_message,
    };
    Some(Submit {
        source_ton,
        source,
        dest_ton,
        destination,
        esm_class,
        registered_delivery,
        data_coding,
        message,
    })
}

/// A submit_sm body (used by our tests as the client, and for deliver_sm).
pub fn submit_body(s: &Submit, extra_tlvs: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let (short, payload) = if s.message.len() <= 254 {
        (s.message.as_slice(), None)
    } else {
        (&[][..], Some(s.message.as_slice()))
    };
    let mut w = Writer::default()
        .cstring("")
        .u8(s.source_ton)
        .u8(1)
        .cstring(&s.source)
        .u8(s.dest_ton)
        .u8(1)
        .cstring(&s.destination)
        .u8(s.esm_class)
        .u8(0)
        .u8(0)
        .cstring("")
        .cstring("")
        .u8(s.registered_delivery)
        .u8(0)
        .u8(s.data_coding)
        .u8(0)
        .u8(short.len() as u8)
        .raw(short);
    if let Some(payload) = payload {
        w = w.tlv(tag::MESSAGE_PAYLOAD, payload);
    }
    for (t, v) in extra_tlvs {
        w = w.tlv(*t, v);
    }
    w.bytes
}

/// Turns message bytes into text using the data_coding.
/// 0 = SMSC default (treated as ASCII/Latin-1, as most clients send it),
/// 1 = IA5/ASCII, 3 = Latin-1, 8 = UCS-2 (UTF-16 big-endian).
pub fn decode_text(data_coding: u8, bytes: &[u8]) -> Option<String> {
    match data_coding {
        0 | 1 | 3 => Some(bytes.iter().map(|b| *b as char).collect()),
        8 => {
            if bytes.len() % 2 != 0 {
                return None;
            }
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16(&units).ok()
        }
        _ => None,
    }
}

/// Text back to bytes: Latin-1 if it fits (coding 3), else UCS-2 (coding 8).
pub fn encode_text(text: &str) -> (u8, Vec<u8>) {
    if text.chars().all(|c| (c as u32) < 256) {
        (3, text.chars().map(|c| c as u8).collect())
    } else {
        (
            8,
            text.encode_utf16().flat_map(|u| u.to_be_bytes()).collect(),
        )
    }
}

/// Splits a user data header off a message: (reference, total, part, rest).
/// Supports the two concatenation headers (8-bit and 16-bit references).
pub fn split_udh(message: &[u8]) -> Option<(u16, u8, u8, &[u8])> {
    let header_len = *message.first()? as usize;
    let header = message.get(1..1 + header_len)?;
    let rest = message.get(1 + header_len..)?;
    let mut i = 0;
    while i + 2 <= header.len() {
        let (iei, len) = (header[i], header[i + 1] as usize);
        let value = header.get(i + 2..i + 2 + len)?;
        match (iei, len) {
            (0x00, 3) => return Some((value[0] as u16, value[1], value[2], rest)),
            (0x08, 4) => {
                return Some((
                    u16::from_be_bytes([value[0], value[1]]),
                    value[2],
                    value[3],
                    rest,
                ))
            }
            _ => {}
        }
        i += 2 + len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_bind_round_trip() {
        let bind = Bind {
            system_id: "acme".into(),
            password: "secret12".into(),
            system_type: "".into(),
            interface_version: 0x34,
        };
        let pdu = encode(command::BIND_TRANSCEIVER, 0, 7, &bind_body(&bind));
        let header = Header::parse(pdu[..16].try_into().unwrap());
        assert_eq!(
            header,
            Header {
                length: pdu.len() as u32,
                command_id: command::BIND_TRANSCEIVER,
                status: 0,
                sequence: 7
            }
        );
        assert_eq!(parse_bind(&pdu[16..]), Some(bind));
        // Password longer than SMPP allows: rejected.
        let long = Writer::default()
            .cstring("acme")
            .cstring("123456789")
            .cstring("")
            .u8(0x34)
            .bytes;
        assert_eq!(parse_bind(&long), None);
    }

    #[test]
    fn submit_round_trip_and_payload() {
        let mut s = Submit {
            source_ton: 5,
            source: "ACME".into(),
            dest_ton: 1,
            destination: "254712345678".into(),
            esm_class: 0,
            registered_delivery: 1,
            data_coding: 3,
            message: b"Hello".to_vec(),
        };
        assert_eq!(parse_submit(&submit_body(&s, &[])), Some(s.clone()));
        assert!(s.wants_receipt() && !s.has_udh());
        s.message = vec![b'x'; 600];
        let body = submit_body(&s, &[]);
        assert_eq!(
            parse_submit(&body).unwrap().message.len(),
            600,
            "message_payload TLV"
        );
        // Truncated bodies are refused, not panicked on.
        for cut in [0, 5, 20, body.len() - 1] {
            assert!(parse_submit(&body[..cut]).is_none());
        }
    }

    #[test]
    fn text_codings_and_udh() {
        assert_eq!(
            decode_text(8, &[0x00, 0x48, 0x04, 0x31]).as_deref(),
            Some("Hб")
        );
        assert_eq!(
            decode_text(3, &[0x63, 0x61, 0x66, 0xE9]).as_deref(),
            Some("café")
        );
        assert_eq!(decode_text(8, &[0x00]), None);
        assert_eq!(decode_text(4, b"bin"), None);
        assert_eq!(encode_text("café"), (3, vec![0x63, 0x61, 0x66, 0xE9]));
        assert_eq!(encode_text("б").0, 8);
        let part = [0x05, 0x00, 0x03, 0x2A, 0x02, 0x01, b'h', b'i'];
        assert_eq!(split_udh(&part), Some((0x2A, 2, 1, &b"hi"[..])));
        let part16 = [0x06, 0x08, 0x04, 0x01, 0x02, 0x03, 0x03, b'!'];
        assert_eq!(split_udh(&part16), Some((0x0102, 3, 3, &b"!"[..])));
        assert_eq!(split_udh(&[0x05, 0x00]), None);
    }
}
