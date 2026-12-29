pub struct Segment<'a> {
    pub marker: u8,
    pub data: &'a [u8],
}

pub struct Jpeg<'a> {
    pub segments: Vec<Segment<'a>>,
    pub bytes: &'a [u8],
    pub len: usize,
}

const MAX_ATTEMPTS: usize = 64;
const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const ISO_GAIN_MAP: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";
const ICC: &[u8] = b"ICC_PROFILE\0";
const EXIF: &[u8] = b"Exif\0\0";

impl<'a> Jpeg<'a> {
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if !data.starts_with(&[0xff, 0xd8]) {
            return None;
        }
        let mut segments = Vec::new();
        let mut at = 2;
        loop {
            while *data.get(at)? != 0xff {
                at += 1;
            }
            while *data.get(at)? == 0xff {
                at += 1;
            }
            let marker = data[at];
            at += 1;
            match marker {
                0xd9 => break,
                0x00 | 0x01 | 0xd0..=0xd7 => {}
                _ => {
                    let len = u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]) as usize;
                    segments.push(Segment {
                        marker,
                        data: data.get(at + 2..at + len.max(2))?,
                    });
                    at += len.max(2);
                }
            }
        }
        Some(Self {
            segments,
            bytes: &data[..at],
            len: at,
        })
    }

    fn payload(&self, marker: u8, prefix: &[u8]) -> Option<&'a [u8]> {
        self.segments
            .iter()
            .filter(|segment| segment.marker == marker)
            .find_map(|segment| segment.data.strip_prefix(prefix))
    }

    pub fn xmp(&self) -> Option<&'a str> {
        std::str::from_utf8(self.payload(0xe1, XMP)?).ok()
    }

    pub fn iso_gain_map(&self) -> Option<&'a [u8]> {
        self.payload(0xe2, ISO_GAIN_MAP)
    }

    pub fn exif(&self) -> Option<&'a [u8]> {
        self.payload(0xe1, EXIF)
    }

    pub fn icc(&self) -> Option<Vec<u8>> {
        let mut chunks: Vec<(u8, &[u8])> = self
            .segments
            .iter()
            .filter(|segment| segment.marker == 0xe2)
            .filter_map(|segment| segment.data.strip_prefix(ICC))
            .filter_map(|chunk| Some((*chunk.first()?, chunk.get(2..)?)))
            .collect();
        chunks.sort_by_key(|(index, _)| *index);
        let data = chunks.into_iter().flat_map(|(_, data)| data).copied();
        Some(data.collect::<Vec<u8>>()).filter(|data| !data.is_empty())
    }
}

pub fn embedded(data: &[u8]) -> impl Iterator<Item = Jpeg<'_>> {
    let mut at = 0;
    let mut attempts = 0..MAX_ATTEMPTS;
    std::iter::from_fn(move || {
        loop {
            attempts.next()?;
            let found = data
                .get(at..)?
                .windows(3)
                .position(|w| w == [0xff, 0xd8, 0xff])?;
            at += found;
            if let Some(jpeg) = Jpeg::parse(&data[at..]) {
                at += jpeg.len;
                return Some(jpeg);
            }
            at += 3;
        }
    })
}
