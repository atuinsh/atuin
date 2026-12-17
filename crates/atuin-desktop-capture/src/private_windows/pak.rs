//! Reads the strings of Chromium's resource packs, the `.pak` files that hold a browser's
//! translations.
//!
//! A pack starts with a header and an index of its resources, sorted by id. Version 4 and
//! version 5 differ in their headers, and version 5 adds a table of aliases, which point an id
//! at the data of another resource. Edge writes a variant of version 5 whose counts and ids
//! take 32 bits. Offsets take 32 bits in every layout. The two layouts of version 5 are told
//! apart by where the data starts: the first resource begins right after the alias table.

use std::fs::File;
use std::io::{self, Read as _, Seek as _, SeekFrom};
use std::path::Path;

/// A text that [`Pak::find_each`] found, and the resource that holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoundText<'t> {
    pub text: &'t str,
    pub id: ResourceId,
}

/// One entry of a pack's index.
#[derive(Clone, Copy)]
struct Entry {
    id: u32,
    /// Where the resource's data starts. The data ends where the next entry's starts.
    offset: usize,
}

/// A resource's byte span in the pack file.
struct ByteRange {
    start: u64,
    end: u64,
}

/// A matched entry index in the resource table, paired with the text that it matched.
#[derive(Clone, Copy)]
struct MatchedEntry<'t> {
    entry: u32,
    text: &'t str,
}

/// The id of a resource in a pack. The same message has the same id in every pack of one
/// build, and a different id in another build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ResourceId(u32);

/// Width of an integer field in a pack header or index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IntWidth {
    U16,
    U32,
}

impl IntWidth {
    const fn bytes(self) -> usize {
        match self {
            Self::U16 => 2,
            Self::U32 => 4,
        }
    }

    const fn bytes_u64(self) -> u64 {
        self.bytes() as u64
    }

    fn read(self, bytes: &[u8]) -> Option<u32> {
        match self {
            Self::U16 => bytes.first_chunk().map(|&pair| u32::from(u16::from_le_bytes(pair))),
            Self::U32 => bytes.first_chunk().map(|&quad| u32::from_le_bytes(quad)),
        }
    }
}

/// Where the parts of a pack lie, and how wide its fields are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    /// How many resources the index lists. The index holds one more entry, which marks the
    /// end of the last resource.
    resources: u32,
    aliases: u32,
    /// Where the index starts.
    index: u64,
    /// The width of an id, and of an alias's index into the resources.
    id_width: IntWidth,
    encoding: Encoding,
}

impl Layout {
    /// The width of an offset, which is 32 bits in every layout.
    const OFFSET_WIDTH: u64 = 4;

    const fn entry_size(self) -> u64 {
        self.id_width.bytes_u64() + Self::OFFSET_WIDTH
    }

    const fn alias_size(self) -> u64 {
        2 * self.id_width.bytes_u64()
    }

    const fn aliases_start(self) -> u64 {
        self.index + (self.resources as u64 + 1) * self.entry_size()
    }

    const fn data_start(self) -> u64 {
        self.aliases_start() + (self.aliases as u64) * self.alias_size()
    }

    /// Reads the layout from the first bytes of a pack.
    fn parse(header: &[u8; HEADER_SIZE]) -> Option<Self> {
        let u16_at = |at: usize| u16::from_le_bytes([header[at], header[at + 1]]);
        let u32_at = |at: usize| {
            u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
        };
        match u32_at(0) {
            4 => Some(Self {
                resources: u32_at(4),
                aliases: 0,
                index: 9,
                id_width: IntWidth::U16,
                encoding: Encoding::from_byte(header[8])?,
            }),
            5 => {
                let encoding = Encoding::from_byte(header[4])?;
                let narrow = Self {
                    resources: u32::from(u16_at(8)),
                    aliases: u32::from(u16_at(10)),
                    index: 12,
                    id_width: IntWidth::U16,
                    encoding,
                };
                let wide = Self {
                    resources: u32_at(8),
                    aliases: u32_at(12),
                    index: 16,
                    id_width: IntWidth::U32,
                    encoding,
                };
                // The first entry's offset follows its id.
                let first_offset = |layout: Self| {
                    let at = usize::try_from(layout.index).ok()? + layout.id_width.bytes();
                    header.get(at..at + 4).map(|_| u64::from(u32_at(at)))
                };
                [narrow, wide]
                    .into_iter()
                    .find(|&layout| first_offset(layout) == Some(layout.data_start()))
            }
            _ => None,
        }
    }
}

/// The header of either layout of version 5 fits in this many bytes, together with the first
/// entry of the index.
const HEADER_SIZE: usize = 24;

/// How the resources of a pack encode text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Binary,
    Utf8,
    Utf16,
}

impl Encoding {
    const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Binary),
            1 => Some(Self::Utf8),
            2 => Some(Self::Utf16),
            _ => None,
        }
    }

    fn decode(self, bytes: Vec<u8>) -> Option<String> {
        match self {
            Self::Binary => None,
            Self::Utf8 => String::from_utf8(bytes).ok(),
            Self::Utf16 => {
                let (chunks, remainder) = bytes.as_chunks::<2>();
                if !remainder.is_empty() {
                    return None;
                }
                let units = chunks.iter().map(|&pair| u16::from_le_bytes(pair));
                char::decode_utf16(units).collect::<Result<String, _>>().ok()
            }
        }
    }
}

/// An open pack, which reads one resource at a time.
pub struct Pak {
    file: File,
    layout: Layout,
}

impl Pak {
    /// Opens the pack at `path`. Returns `None` when the file is not a pack of a known
    /// layout.
    pub fn open(path: &Path) -> io::Result<Option<Self>> {
        let mut file = File::open(path)?;
        // A pack with few resources can be shorter than the header buffer, so the rest of the
        // buffer stays zero.
        let mut header = [0; HEADER_SIZE];
        let mut filled = 0;
        while filled < HEADER_SIZE {
            match file.read(&mut header[filled..])? {
                0 => break,
                read => filled += read,
            }
        }
        Ok(Layout::parse(&header).map(|layout| Self { file, layout }))
    }

    /// The text of the resource `id`. Returns `None` when the pack lacks the resource, when the
    /// resource is longer than [`MAX_TEXT`], or when the resource is not valid text.
    pub fn get(&mut self, id: ResourceId) -> io::Result<Option<String>> {
        let Some(entry) = self.entry_of(id)? else {
            return Ok(None);
        };
        let ByteRange { start, end } = self.offset_range(entry)?;
        let Some(length) = end.checked_sub(start).and_then(|len| usize::try_from(len).ok()) else {
            return Ok(None);
        };
        if length > MAX_TEXT {
            return Ok(None);
        }
        let mut bytes = vec![0; length];
        self.file.seek(SeekFrom::Start(start))?;
        self.file.read_exact(&mut bytes)?;
        Ok(self.layout.encoding.decode(bytes))
    }

    /// Finds every resource, including version 5 aliases, whose text equals one of `texts`, in
    /// one read of the pack.
    pub fn find_each<'t>(&mut self, texts: &[&'t str]) -> io::Result<Vec<FoundText<'t>>> {
        match self.layout.encoding {
            Encoding::Binary => Ok(Vec::new()),
            Encoding::Utf8 => {
                let data = self.read_all()?;
                Ok(self.find_bytes(&data, texts, texts))
            }
            Encoding::Utf16 => {
                let data = self.read_all()?;
                let encoded: Vec<Vec<u8>> = texts
                    .iter()
                    .map(|text| text.encode_utf16().flat_map(u16::to_le_bytes).collect())
                    .collect();
                Ok(self.find_bytes(&data, texts, &encoded))
            }
        }
    }

    fn read_all(&mut self) -> io::Result<Vec<u8>> {
        let mut data = Vec::new();
        self.file.seek(SeekFrom::Start(0))?;
        self.file.read_to_end(&mut data)?;
        Ok(data)
    }

    /// Scans `data` for every resource entry and alias whose raw bytes equal one of `wanted`.
    fn find_bytes<'t, B: AsRef<[u8]>>(
        &self,
        data: &[u8],
        texts: &[&'t str],
        wanted: &[B],
    ) -> Vec<FoundText<'t>> {
        let layout = self.layout;
        let entry_at = |entry: u32| -> Option<Entry> {
            let at = usize::try_from(layout.index + u64::from(entry) * layout.entry_size()).ok()?;
            let id = layout.id_width.read(data.get(at..)?)?;
            let offset = IntWidth::U32.read(data.get(at + layout.id_width.bytes()..)?)?;
            Some(Entry {
                id,
                offset: usize::try_from(offset).ok()?,
            })
        };
        let mut found: Vec<FoundText<'t>> = Vec::new();
        let mut matched_entries: Vec<MatchedEntry<'t>> = Vec::new();
        let Some(mut this) = entry_at(0) else {
            return found;
        };
        for entry in 0..layout.resources {
            let Some(next) = entry_at(entry + 1) else {
                break;
            };
            if let Some(bytes) = data.get(this.offset..next.offset) {
                for (&text, expected) in texts.iter().zip(wanted) {
                    if bytes == expected.as_ref() {
                        found.push(FoundText {
                            text,
                            id: ResourceId(this.id),
                        });
                        matched_entries.push(MatchedEntry { entry, text });
                    }
                }
            }
            this = next;
        }
        if !matched_entries.is_empty() && layout.aliases > 0 {
            let aliases_start = layout.aliases_start();
            let alias_size = layout.alias_size();
            let id_bytes = layout.id_width.bytes();
            for alias in 0..layout.aliases {
                let Some(at) = usize::try_from(aliases_start + u64::from(alias) * alias_size).ok()
                else {
                    break;
                };
                let (Some(alias_id), Some(target_entry)) = (
                    data.get(at..).and_then(|slice| layout.id_width.read(slice)),
                    data.get(at + id_bytes..).and_then(|slice| layout.id_width.read(slice)),
                ) else {
                    break;
                };
                for matched in &matched_entries {
                    if target_entry == matched.entry {
                        found.push(FoundText {
                            text: matched.text,
                            id: ResourceId(alias_id),
                        });
                    }
                }
            }
        }
        found
    }

    /// The position of `id` in the index, looked up through the aliases when the index lacks
    /// it.
    fn entry_of(&mut self, id: ResourceId) -> io::Result<Option<u32>> {
        let layout = self.layout;
        if let Some(entry) = self.search(layout.index, layout.resources, layout.entry_size(), id)? {
            return Ok(Some(entry));
        }
        let start = layout.aliases_start();
        let Some(alias) = self.search(start, layout.aliases, layout.alias_size(), id)? else {
            return Ok(None);
        };
        let at = start + u64::from(alias) * layout.alias_size() + layout.id_width.bytes_u64();
        let entry = self.uint_at(at, layout.id_width)?;
        Ok((entry < layout.resources).then_some(entry))
    }

    /// Searches `count` records of `size` bytes from `start`, each starting with an id, for
    /// `id`. The records are sorted by id.
    fn search(
        &mut self,
        start: u64,
        count: u32,
        size: u64,
        ResourceId(id): ResourceId,
    ) -> io::Result<Option<u32>> {
        let (mut low, mut high) = (0, count);
        while low < high {
            let middle = low + (high - low) / 2;
            let found = self.uint_at(start + u64::from(middle) * size, self.layout.id_width)?;
            match found.cmp(&id) {
                std::cmp::Ordering::Equal => return Ok(Some(middle)),
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
            }
        }
        Ok(None)
    }

    /// Reads the start offset of `entry` and the start offset of `entry + 1` in one seek and
    /// read.
    fn offset_range(&mut self, entry: u32) -> io::Result<ByteRange> {
        let layout = self.layout;
        let id_bytes = layout.id_width.bytes();
        let at =
            layout.index + u64::from(entry) * layout.entry_size() + layout.id_width.bytes_u64();
        // Bytes: [start: 4][next_id: id_bytes][end: 4]
        let mut buf = [0u8; 12];
        let span = &mut buf[..8 + id_bytes];
        self.file.seek(SeekFrom::Start(at))?;
        self.file.read_exact(span)?;
        let start =
            IntWidth::U32.read(span).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
        let end = IntWidth::U32
            .read(&span[4 + id_bytes..])
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
        Ok(ByteRange {
            start: u64::from(start),
            end: u64::from(end),
        })
    }

    fn uint_at(&mut self, at: u64, width: IntWidth) -> io::Result<u32> {
        let mut bytes = [0; 4];
        let bytes = &mut bytes[..width.bytes()];
        self.file.seek(SeekFrom::Start(at))?;
        self.file.read_exact(bytes)?;
        width.read(bytes).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }
}

/// The longest text that a lookup reads. Titles are short, and a corrupt offset must not make
/// a lookup allocate the size of the file.
const MAX_TEXT: usize = 4096;

#[cfg(test)]
pub mod tests {
    use std::io::Write as _;
    use std::path::PathBuf;

    use proptest::prelude::*;
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::*;

    /// The layouts that [`build`] can write.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Built {
        Version4,
        Version5,
        /// Edge's variant of version 5, with 32-bit fields.
        Wide,
    }

    /// A resource that [`build`] writes.
    #[derive(Debug, Clone, Copy)]
    pub struct Resource<'a> {
        pub id: u32,
        pub text: &'a str,
    }

    /// An alias that [`build`] writes: `id` reads as the resource at position `entry`.
    #[derive(Debug, Clone, Copy)]
    pub struct Alias {
        pub id: u32,
        pub entry: u32,
    }

    /// Writes a UTF-8 pack with `resources` and `aliases`, both sorted by id.
    pub fn build(layout: Built, resources: &[Resource<'_>], aliases: &[Alias]) -> Vec<u8> {
        let raw: Vec<(u32, &[u8])> =
            resources.iter().map(|resource| (resource.id, resource.text.as_bytes())).collect();
        build_raw(layout, 1, &raw, aliases)
    }

    fn build_raw(
        layout: Built,
        encoding: u8,
        resources: &[(u32, &[u8])],
        aliases: &[Alias],
    ) -> Vec<u8> {
        let count = u32::try_from(resources.len()).unwrap();
        let alias_count = u32::try_from(aliases.len()).unwrap();
        let mut out = Vec::new();
        let (id_width, header_len) = match layout {
            Built::Version4 => {
                out.extend(4u32.to_le_bytes());
                out.extend(count.to_le_bytes());
                out.push(encoding);
                (2, 9)
            }
            Built::Version5 => {
                out.extend(5u32.to_le_bytes());
                out.extend([encoding, 0, 0, 0]);
                out.extend(u16::try_from(count).unwrap().to_le_bytes());
                out.extend(u16::try_from(alias_count).unwrap().to_le_bytes());
                (2, 12)
            }
            Built::Wide => {
                out.extend(5u32.to_le_bytes());
                out.extend([encoding, 0, 0, 0]);
                out.extend(count.to_le_bytes());
                out.extend(alias_count.to_le_bytes());
                (4, 16)
            }
        };
        let put = |out: &mut Vec<u8>, value: u32, width: usize| {
            out.extend(&value.to_le_bytes()[..width]);
        };
        let entry_size = id_width + 4;
        let alias_size = if layout == Built::Version4 {
            0
        } else {
            2 * id_width
        };
        let mut offset = u32::try_from(
            header_len + (resources.len() + 1) * entry_size + aliases.len() * alias_size,
        )
        .unwrap();
        let end_id = resources.last().map_or(0, |&(id, _)| id + 1);
        for &(id, data) in resources.iter().chain(&[(end_id, &[][..])]) {
            put(&mut out, id, id_width);
            put(&mut out, offset, 4);
            offset += u32::try_from(data.len()).unwrap();
        }
        for alias in aliases {
            put(&mut out, alias.id, id_width);
            put(&mut out, alias.entry, id_width);
        }
        for &(_, data) in resources {
            out.extend(data);
        }
        out
    }

    /// Writes `bytes` to `name` in `dir`, and returns its path.
    pub fn write(dir: &TempDir, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.path().join(name);
        File::create(&path).unwrap().write_all(bytes).unwrap();
        path
    }

    #[fixture]
    pub fn dir() -> TempDir {
        tempfile::tempdir().unwrap()
    }

    fn open(dir: &TempDir, bytes: &[u8]) -> Pak {
        Pak::open(&write(dir, "test.pak", bytes)).unwrap().expect("a pack of a known layout")
    }

    #[rstest]
    fn reads_resources_and_aliases(
        dir: TempDir,
        #[values(Built::Version4, Built::Version5, Built::Wide)] layout: Built,
    ) {
        let aliases: &[Alias] = if layout == Built::Version4 {
            &[]
        } else {
            &[Alias { id: 15, entry: 1 }]
        };
        let texts = [
            Resource { id: 3, text: "one" },
            Resource {
                id: 11,
                text: "$1 (Incognito)",
            },
            Resource {
                id: 40,
                text: "last",
            },
        ];
        let bytes = build(layout, &texts, aliases);
        let mut pak = open(&dir, &bytes);
        assert_eq!(pak.get(ResourceId(3)).unwrap().as_deref(), Some("one"));
        assert_eq!(pak.get(ResourceId(40)).unwrap().as_deref(), Some("last"));
        assert_eq!(pak.get(ResourceId(4)).unwrap(), None);
        let mut expected = vec![
            FoundText {
                text: "$1 (Incognito)",
                id: ResourceId(11),
            },
            FoundText {
                text: "last",
                id: ResourceId(40),
            },
        ];
        if layout != Built::Version4 {
            expected.push(FoundText {
                text: "$1 (Incognito)",
                id: ResourceId(15),
            });
            assert_eq!(pak.get(ResourceId(15)).unwrap().as_deref(), Some("$1 (Incognito)"));
        }
        assert_eq!(pak.find_each(&["(Incognito)", "last", "$1 (Incognito)"]).unwrap(), expected);
    }

    #[rstest]
    fn find_each_returns_all_matching_ids_and_aliases(dir: TempDir) {
        let texts = [
            Resource {
                id: 10,
                text: "$1 (Incognito)",
            },
            Resource {
                id: 20,
                text: "$1 (Incognito)",
            },
        ];
        let aliases = [Alias { id: 30, entry: 0 }, Alias { id: 40, entry: 1 }];
        let mut pak = open(&dir, &build(Built::Version5, &texts, &aliases));
        assert_eq!(pak.find_each(&["$1 (Incognito)"]).unwrap(), [
            FoundText {
                text: "$1 (Incognito)",
                id: ResourceId(10),
            },
            FoundText {
                text: "$1 (Incognito)",
                id: ResourceId(20),
            },
            FoundText {
                text: "$1 (Incognito)",
                id: ResourceId(30),
            },
            FoundText {
                text: "$1 (Incognito)",
                id: ResourceId(40),
            },
        ]);
    }

    #[rstest]
    fn rejects_oversized_and_odd_length_utf16_resources(dir: TempDir) {
        let huge = "a".repeat(MAX_TEXT + 1);
        let mut pak = open(&dir, &build(Built::Version5, &[Resource { id: 1, text: &huge }], &[]));
        assert_eq!(pak.get(ResourceId(1)).unwrap(), None);

        let odd_utf16 = build_raw(Built::Version5, 2, &[(1, &[b'a', 0, b'b'])], &[]);
        let mut pak = open(&dir, &odd_utf16);
        assert_eq!(pak.get(ResourceId(1)).unwrap(), None);
    }

    #[rstest]
    fn reads_and_finds_utf16_resources_and_aliases(
        dir: TempDir,
        #[values(Built::Version5, Built::Wide)] layout: Built,
    ) {
        let encode =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let private = encode("$1 („InPrivate“)");
        let other = encode("plain");
        let raw =
            build_raw(layout, 2, &[(7, other.as_slice()), (19, private.as_slice())], &[Alias {
                id: 25,
                entry: 1,
            }]);
        let mut pak = open(&dir, &raw);
        assert_eq!(pak.get(ResourceId(7)).unwrap().as_deref(), Some("plain"));
        assert_eq!(pak.get(ResourceId(19)).unwrap().as_deref(), Some("$1 („InPrivate“)"));
        assert_eq!(pak.get(ResourceId(25)).unwrap().as_deref(), Some("$1 („InPrivate“)"));
        assert_eq!(pak.find_each(&["$1 („InPrivate“)"]).unwrap(), [
            FoundText {
                text: "$1 („InPrivate“)",
                id: ResourceId(19),
            },
            FoundText {
                text: "$1 („InPrivate“)",
                id: ResourceId(25),
            },
        ]);
    }

    #[rstest]
    #[case::empty(&[])]
    #[case::short(&[5, 0, 0, 0])]
    #[case::version_6(&[6, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])]
    fn rejects_unknown_files(dir: TempDir, #[case] bytes: &[u8]) {
        let path = write(&dir, "bad.pak", bytes);
        assert!(!matches!(Pak::open(&path), Ok(Some(_))));
    }

    proptest! {
        #[rstest]
        fn every_resource_reads_back(
            texts in prop::collection::btree_map(0u32..60_000, "[a-zé()$1 ]{0,20}", 1..40),
            wide in any::<bool>(),
        ) {
            let dir = dir();
            let resources: Vec<Resource<'_>> =
                texts.iter().map(|(&id, text)| Resource { id, text }).collect();
            let layout = if wide { Built::Wide } else { Built::Version5 };
            let mut pak = open(&dir, &build(layout, &resources, &[]));
            for resource in &resources {
                let read = pak.get(ResourceId(resource.id)).unwrap();
                prop_assert_eq!(read.as_deref(), Some(resource.text));
            }
        }
    }
}
