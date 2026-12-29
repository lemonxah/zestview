use super::Bytes;

pub struct ToneMap {
    pub payload: Vec<u8>,
    pub gain_item: u32,
}

struct Extent {
    offset: u64,
    len: u64,
}

struct Location {
    item: u32,
    method: u16,
    extents: Vec<Extent>,
}

fn boxes(data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut bytes = Bytes::new(data);
    std::iter::from_fn(move || {
        let start = bytes.rest().len();
        let size = bytes.u32()? as usize;
        let kind = bytes.take(4)?;
        let size = match size {
            0 => start,
            1 => usize::try_from(bytes.uint(8)?).ok()?,
            size => size,
        };
        let header = start - bytes.rest().len();
        Some((kind, bytes.take(size.checked_sub(header)?)?))
    })
}

fn find<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data).find(|(k, _)| k == kind).map(|(_, body)| body)
}

fn tone_map_item(iinf: &[u8]) -> Option<u32> {
    let mut bytes = Bytes::new(iinf);
    let version = bytes.u32()? >> 24;
    bytes.take(if version == 0 { 2 } else { 4 })?;
    boxes(bytes.rest())
        .filter(|(kind, _)| kind == b"infe")
        .find_map(|(_, body)| {
            let mut bytes = Bytes::new(body);
            let version = bytes.u32()? >> 24;
            let id = match version {
                2 => u32::from(bytes.u16()?),
                3 => bytes.u32()?,
                _ => return None,
            };
            bytes.take(2)?;
            (bytes.take(4)? == b"tmap").then_some(id)
        })
}

fn derived_from(iref: &[u8], item: u32) -> Option<Vec<u32>> {
    let mut bytes = Bytes::new(iref);
    let width = if bytes.u32()? >> 24 == 0 { 2 } else { 4 };
    boxes(bytes.rest())
        .filter(|(kind, _)| kind == b"dimg")
        .find_map(|(_, body)| {
            let mut bytes = Bytes::new(body);
            if bytes.uint(width)? != u64::from(item) {
                return None;
            }
            let count = bytes.u16()?;
            (0..count)
                .map(|_| bytes.uint(width).map(|id| id as u32))
                .collect()
        })
}

fn location(iloc: &[u8], item: u32) -> Option<Location> {
    let mut bytes = Bytes::new(iloc);
    let version = bytes.u32()? >> 24;
    let sizes = bytes.u16()?;
    let nibble = |shift: u16| usize::from(sizes >> shift & 15);
    let (offset_size, len_size, base_size) = (nibble(12), nibble(8), nibble(4));
    let index_size = if version == 0 { 0 } else { nibble(0) };
    let id_size = if version < 2 { 2 } else { 4 };
    let count = bytes.uint(id_size)?;
    for _ in 0..count {
        let id = bytes.uint(id_size)? as u32;
        let method = if version == 0 { 0 } else { bytes.u16()? & 15 };
        bytes.take(2)?;
        let base = bytes.uint(base_size)?;
        let extents = bytes.u16()?;
        let extents = (0..extents)
            .map(|_| {
                bytes.take(index_size)?;
                Some(Extent {
                    offset: base.checked_add(bytes.uint(offset_size)?)?,
                    len: bytes.uint(len_size)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        if id == item {
            return Some(Location {
                item: id,
                method,
                extents,
            });
        }
    }
    None
}

pub fn tone_map(file: &[u8]) -> Option<ToneMap> {
    let meta = find(file, b"meta")?.get(4..)?;
    let item = tone_map_item(find(meta, b"iinf")?)?;
    let inputs = derived_from(find(meta, b"iref")?, item)?;
    let location = location(find(meta, b"iloc")?, item)?;
    debug_assert_eq!(location.item, item);
    let source = match location.method {
        0 => file,
        1 => find(meta, b"idat")?,
        _ => return None,
    };
    let mut payload = Vec::new();
    for extent in &location.extents {
        let start = usize::try_from(extent.offset).ok()?;
        let len = usize::try_from(extent.len).ok()?;
        payload.extend_from_slice(source.get(start..start.checked_add(len)?)?);
    }
    Some(ToneMap {
        payload,
        gain_item: *inputs.get(1)?,
    })
}
