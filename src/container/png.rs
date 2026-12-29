use super::Bytes;

const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Debug, Default, PartialEq)]
pub struct Header {
    pub cicp: Option<[u8; 4]>,
    pub frames: Option<u32>,
}

pub fn header(data: &[u8]) -> Header {
    let mut header = Header::default();
    let Some(data) = data.strip_prefix(SIGNATURE) else {
        return header;
    };
    let mut bytes = Bytes::new(data);
    while let Some(len) = bytes.u32() {
        let (Some(kind), Some(chunk)) = (bytes.take(4), bytes.take(len as usize)) else {
            break;
        };
        match kind {
            b"cICP" => header.cicp = chunk.try_into().ok(),
            b"acTL" => header.frames = Bytes::new(chunk).u32(),
            b"IDAT" => break,
            _ => {}
        }
        if bytes.take(4).is_none() {
            break;
        }
    }
    header
}
