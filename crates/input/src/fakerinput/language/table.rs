//! Windows' own keyboard layouts as a table, and which of them a viewer's characters call for.
//!
//! `layouts.tsv` is made by `scripts/layout-table.ts`, whose head describes its lines. Input methods,
//! languages without a number of their own and layouts not from Microsoft are not in it.

use std::sync::OnceLock;

/// The scan codes of the typing keys but the space bar, in the table's order.
const KEYS: [u16; 48] = [
    0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x10, 0x11, 0x12, 0x13,
    0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x1B, 0x1E, 0x1F, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25,
    0x26, 0x27, 0x28, 0x29, 0x2B, 0x2C, 0x2D, 0x2E, 0x2F, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x56,
];
const DEAD: char = '\u{2400}';
/// Chosen before others that fit as well: nearly every keyboard types plain English or Russian.
const PLAIN: [LayoutId; 2] = [LayoutId(0x0000_0409), LayoutId(0x0000_0419)];

/// A layout as the registry names it (`KLID`): its language is the low word.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct LayoutId(pub(crate) u32);

impl LayoutId {
    pub(crate) fn lang(self) -> u16 {
        (self.0 & 0xffff) as u16
    }

    /// As `InstallLayoutOrTip` and the person's list of languages name it: `0422:00020422`.
    pub(crate) fn tip(self) -> String {
        format!("{:04X}:{:08X}", self.lang(), self.0)
    }
}

pub(crate) struct Layout {
    pub(crate) id: LayoutId,
    /// Its language's default.
    default: bool,
    vks: [u8; KEYS.len()],
    /// Caps Lock turns the key's Shift round.
    caps: [bool; KEYS.len()],
    plain: [char; KEYS.len()],
    shifted: [char; KEYS.len()],
}

fn at(scan: u16) -> Option<usize> {
    KEYS.iter().position(|&key| key == scan)
}

impl Layout {
    /// What the key makes; `None`: nothing, or a dead key.
    pub(crate) fn makes(&self, scan: u16, shift: bool, caps: bool) -> Option<char> {
        let key = at(scan)?;
        let shift = shift ^ (caps && self.caps[key]);
        let made = if shift {
            self.shifted[key]
        } else {
            self.plain[key]
        };
        (made != ' ' && made != DEAD).then_some(made)
    }

    /// The virtual key of a typing key; `None`: not one of the table's.
    pub(crate) fn vk(&self, scan: u16) -> Option<u8> {
        at(scan).map(|key| self.vks[key])
    }

    /// With either Caps Lock, whatever the case.
    fn types(&self, typed: &Typed) -> bool {
        [false, true].into_iter().any(|caps| {
            self.makes(typed.scan, typed.shift, caps)
                .is_some_and(|made| same_letter(made, typed.ch))
        })
    }
}

pub(crate) fn same_letter(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

/// The keys games are played by: a language that moves them would move the game's.
fn letter_keys() -> impl Iterator<Item = u16> {
    (0x10..=0x19).chain(0x1E..=0x26).chain(0x2C..=0x32)
}

fn row<const N: usize, T: Copy>(from: impl Iterator<Item = T>, fill: T) -> Option<[T; N]> {
    let mut row = [fill; N];
    let mut filled = 0;
    for value in from {
        *row.get_mut(filled)? = value;
        filled += 1;
    }
    (filled == N).then_some(row)
}

fn parse(text: &str) -> Option<Vec<Layout>> {
    let (mut vks, mut caps, mut layouts) = (Vec::new(), Vec::new(), Vec::new());
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields[..] {
            ["v", hex] => {
                let bytes = (0..hex.len()).step_by(2);
                let bytes = bytes.map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok());
                vks.push(row(bytes.collect::<Option<Vec<u8>>>()?.into_iter(), 0)?);
            }
            ["c", keys] => caps.push(row(keys.chars().map(|c| c == '^'), false)?),
            [id, default, vk, cap, plain, shifted] => layouts.push(Layout {
                id: LayoutId(u32::from_str_radix(id, 16).ok()?),
                default: default == "*",
                vks: *vks.get(vk.parse::<usize>().ok()?)?,
                caps: *caps.get(cap.parse::<usize>().ok()?)?,
                plain: row(plain.chars(), ' ')?,
                shifted: row(shifted.chars(), ' ')?,
            }),
            _ => return None,
        }
    }
    Some(layouts)
}

/// Every layout of the table. Read once; a table that cannot be read is empty (a test holds it whole).
pub(crate) fn all() -> &'static [Layout] {
    static TABLE: OnceLock<Vec<Layout>> = OnceLock::new();
    TABLE.get_or_init(|| {
        parse(include_str!("layouts.tsv")).unwrap_or_else(|| {
            tracing::error!("the table of keyboard layouts is unreadable: no language is put");
            Vec::new()
        })
    })
}

pub(crate) fn get(id: LayoutId) -> Option<&'static Layout> {
    all().iter().find(|layout| layout.id == id)
}

/// A key of the viewer's and the character it made there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Typed {
    pub(crate) scan: u16,
    pub(crate) shift: bool,
    pub(crate) ch: char,
}

impl Typed {
    /// Not a sign: `£` is on the layouts of many languages and tells none of them. `ª`, `º` and `µ` are
    /// letters only by name.
    fn is_letter(self) -> bool {
        self.ch.is_alphabetic() && !matches!(self.ch, 'ª' | 'º' | 'µ')
    }
}

/// Why no layout was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoChoice {
    /// A sign alone: another character is waited for.
    Waits,
    /// Every layout that makes the character has the letters' keys elsewhere.
    LettersMove,
    /// None makes it, but in a language the person has.
    None,
}

/// The different characters typed over a connection, by their keys and not as they came: the order would
/// tell what was typed. In memory alone, and gone with the connection.
#[derive(Default)]
pub(crate) struct Seen(pub(super) Vec<(Typed, bool)>);

impl Seen {
    /// Enough for two whole layouts; a viewer that sends more adds nothing.
    const MOST: usize = 512;

    /// The first time `typed` is seen, `lacking` says whether none of the person's layouts makes it.
    pub(crate) fn add(&mut self, typed: Typed, lacking: impl FnOnce() -> bool) {
        if self.0.len() >= Self::MOST {
            return;
        }
        if let Err(at) = self.0.binary_search_by_key(&typed, |(t, _)| *t) {
            self.0.insert(at, (typed, lacking()));
        }
    }

    pub(crate) fn forget(&mut self) {
        let nothing = Typed {
            scan: 0,
            shift: false,
            ch: '\0',
        };
        self.0.fill((nothing, false));
        self.0.clear();
    }

    fn lacking(&self) -> impl Iterator<Item = &Typed> {
        self.0.iter().filter(|(_, lacks)| *lacks).map(|(t, _)| t)
    }

    /// The layout for `last`, a character none of the person's layouts makes. `had`: languages the
    /// person has; `vk`: the virtual keys of the window's layout. `instead`: it replaces one of ours, so
    /// it must make all that is lacking.
    pub(crate) fn choose(
        &self,
        last: Typed,
        had: &[u16],
        mut vk: impl FnMut(u16) -> u8,
        instead: bool,
    ) -> Result<&'static Layout, NoChoice> {
        let front: Vec<(u16, u8)> = letter_keys().map(|scan| (scan, vk(scan))).collect();
        let makes = |l: &&Layout| l.types(&last) && !had.contains(&l.id.lang());
        let mut fits: Vec<&'static Layout> = all().iter().filter(makes).collect();
        if fits.is_empty() {
            return Err(NoChoice::None);
        }
        fits.retain(|l| front.iter().all(|&(scan, vk)| l.vk(scan) == Some(vk)));
        if fits.is_empty() {
            return Err(NoChoice::LettersMove);
        }
        if instead || !last.is_letter() {
            fits.retain(|l| self.lacking().all(|typed| l.types(typed)));
            let alone = self.lacking().count() < 2 && !last.is_letter();
            if fits.is_empty() || alone {
                return Err(NoChoice::Waits);
            }
        }
        let rank = |l: &&Layout| {
            let made = self.0.iter().filter(|(typed, _)| l.types(typed)).count();
            (
                std::cmp::Reverse(made),
                !PLAIN.contains(&l.id),
                !l.default,
                l.id,
            )
        };
        fits.into_iter().min_by_key(rank).ok_or(NoChoice::None)
    }
}
