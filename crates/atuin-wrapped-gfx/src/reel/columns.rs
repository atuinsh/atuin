//! Lists side by side in their final layout, whose parts wait for their cues to appear
//! (W/player/compose/columns.rs).

use atuin_wrapped_film::wire::{Column, ListPart, Prose};

use super::clock::Pace;
use super::layout::{Align, Band, Text, prose_width};
use super::view::ItemKind;

/// The label of an item that has none.
static NO_LABEL: Prose = Prose(Vec::new());

/// The lists of a columns step laid out, handing out each of their parts once.
///
/// The titles sit on the top row, each list's items one per row below its title, each list
/// centred in its own band of the column.
pub(super) struct Lists<'f> {
    lists: Vec<List<'f>>,
}

/// Text on one line at its final cell, and the item it makes.
pub(super) struct Part<'f> {
    pub text: Text<'f>,
    pub col: u16,
    pub row: u16,
    pub kind: ItemKind,
}

/// The parts of one list not handed out yet.
struct List<'f> {
    title: Option<Part<'f>>,
    items: Vec<[Option<Part<'f>>; 2]>,
}

impl<'f> Lists<'f> {
    /// `columns` side by side in `column` from row `top` down, `gap` columns apart.
    pub(super) fn new(
        columns: &'f [Column],
        column: Band,
        top: u16,
        gap: u16,
        pace: &Pace,
    ) -> Self {
        let count = u16::try_from(columns.len()).unwrap_or(u16::MAX);
        let lists = (0..count).zip(columns).map(|(index, list)| {
            let band = column.split(index, count, gap);
            List::new(list, u8::try_from(index).unwrap_or(u8::MAX), band, top, pace)
        });
        Self {
            lists: lists.collect(),
        }
    }

    /// Hands out `part`, unless there is none or it went out already.
    pub(super) fn take(&mut self, part: ListPart) -> Option<Part<'f>> {
        let item = |lists: &mut Self, list: u16, item: u16, at: usize| {
            let list = lists.lists.get_mut(usize::from(list))?;
            list.items.get_mut(usize::from(item))?[at].take()
        };
        match part {
            ListPart::Title { list } => self.lists.get_mut(usize::from(list))?.title.take(),
            ListPart::Label { list, item: at } => item(self, list, at, 0),
            ListPart::Entry { list, item: at } => item(self, list, at, 1),
        }
    }

    /// Hands out the entry on row `item` of every list that still has it.
    pub(super) fn take_row_entries(&mut self, item: u16) -> impl Iterator<Item = Part<'f>> {
        let at = usize::from(item);
        self.lists.iter_mut().filter_map(move |list| list.items.get_mut(at)?[1].take())
    }

    /// Hands out every part not handed out yet, list by list.
    pub(super) fn take_rest(&mut self) -> impl Iterator<Item = Part<'f>> {
        self.lists.iter_mut().flat_map(|list| {
            let items =
                list.items.iter_mut().flat_map(|[label, entry]| [label.take(), entry.take()]);
            std::iter::once(list.title.take()).chain(items).flatten()
        })
    }
}

impl<'f> List<'f> {
    /// `list` in `band`, its title centred on row `top`; the items start in one column, which
    /// centres the widest.
    fn new(list: &'f Column, column: u8, band: Band, top: u16, pace: &Pace) -> Self {
        let mut title = Text::from_prose(&list.title, pace);
        title.fit_on_one_line(band.width);
        let title = Part {
            col: band.align(title.width(), Align::Center),
            row: top,
            text: title,
            kind: ItemKind::ColumnTitle { column },
        };
        let label = |index: usize| list.labels.get(index).unwrap_or(&NO_LABEL);
        let natural = |index: usize, entry: &Prose| {
            prose_width(label(index)).saturating_add(prose_width(entry)).min(band.width)
        };
        let widest =
            list.items.iter().enumerate().map(|(index, entry)| natural(index, entry)).max();
        let col = band.align(widest.unwrap_or(0), Align::Center);
        let items = list.items.iter().enumerate().map(|(index, entry)| {
            let below = u16::try_from(index).unwrap_or(u16::MAX).saturating_add(1);
            let row = top.saturating_add(below);
            let kind = ItemKind::ColumnItem {
                column,
                index: u8::try_from(index).unwrap_or(u8::MAX),
            };
            let mut label = Text::from_prose(label(index), pace);
            label.fit_on_one_line(band.width);
            let width = label.width();
            let mut entry = Text::from_prose(entry, pace);
            entry.fit_on_one_line(band.width.saturating_sub(width));
            [
                Some(Part {
                    text: label,
                    col,
                    row,
                    kind,
                }),
                Some(Part {
                    text: entry,
                    col: col.saturating_add(width),
                    row,
                    kind,
                }),
            ]
        });
        Self {
            title: Some(title),
            items: items.collect(),
        }
    }
}

/// The rows `columns` take side by side: one for the titles, one per item of the longest.
pub(super) fn height(columns: &[Column]) -> u16 {
    let longest = columns.iter().map(|column| column.items.len()).max();
    longest.map_or(0, |longest| u16::try_from(longest).unwrap_or(u16::MAX).saturating_add(1))
}
