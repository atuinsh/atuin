//! Lists side by side in their final layout, whose parts wait for their cues to appear.

use std::iter;

use super::layout::{Align, Band};
use super::text::{Text, prose_width};
use crate::command::client::wrapped::player::script::{ItemId, ListColumn, ListItem, ListPart};
use crate::command::client::wrapped::player::timing::LIST_GAP;

/// The lists of a `Step::Columns` in their final layout, which hand out each of their parts once.
///
/// The titles sit on the top row, and each list's items sit one per row below its title. Each
/// list is centered in its own band of the column.
pub struct Lists<'s> {
    lists: Vec<List<'s>>,
    height: u16,
}

/// Text on one line, at its final position.
pub struct Placed<'s> {
    pub text: Text<'s>,
    pub x: u16,
    pub y: u16,
}

/// The parts of one list that haven't been handed out.
struct List<'s> {
    title: Option<Placed<'s>>,
    items: Vec<Item<'s>>,
}

/// The parts of one item that haven't been handed out.
struct Item<'s> {
    label: Option<Placed<'s>>,
    entry: Option<Placed<'s>>,
}

impl<'s> Lists<'s> {
    /// Lays out `lists` side by side in `column`, from row `top` down.
    pub fn new(lists: &'s [ListColumn], column: Band, top: u16) -> Self {
        let count = u16::try_from(lists.len()).unwrap_or(u16::MAX);
        let laid_out = (0..count)
            .zip(lists)
            .map(|(index, list)| List::new(list, column.split(index, count, LIST_GAP), top));
        Self {
            lists: laid_out.collect(),
            height: height(lists),
        }
    }

    /// The rows that the lists take up.
    pub const fn height(&self) -> u16 {
        self.height
    }

    /// Hands out `part`, unless the lists don't have it or have handed it out already.
    pub fn take(&mut self, part: ListPart) -> Option<Placed<'s>> {
        match part {
            ListPart::Title { list } => self.lists.get_mut(list)?.title.take(),
            ListPart::Label(at) => self.item(at)?.label.take(),
            ListPart::Entry(at) => self.item(at)?.entry.take(),
        }
    }

    /// Hands out the entry of the `item`-th item of every list that still has it.
    pub fn take_row_entries(&mut self, item: usize) -> impl Iterator<Item = Placed<'s>> {
        self.lists.iter_mut().filter_map(move |list| list.items.get_mut(item)?.entry.take())
    }

    /// Hands out every part that hasn't been handed out, list by list.
    pub fn take_rest(&mut self) -> impl Iterator<Item = Placed<'s>> {
        self.lists.iter_mut().flat_map(|list| {
            let items =
                list.items.iter_mut().flat_map(|item| [item.label.take(), item.entry.take()]);
            iter::once(list.title.take()).chain(items).flatten()
        })
    }

    fn item(&mut self, at: ItemId) -> Option<&mut Item<'s>> {
        self.lists.get_mut(at.list)?.items.get_mut(at.item)
    }
}

impl<'s> List<'s> {
    /// Lays out `list` in `band`, with its title on row `top`.
    ///
    /// The title is centered in the band. The items start in the same column, which centers the
    /// widest item in the band.
    fn new(list: &'s ListColumn, band: Band, top: u16) -> Self {
        let mut title = Text::from_prose(&list.title);
        title.fit_on_one_line(band.width);
        let title = Placed {
            x: band.align(title.width(), Align::Center),
            y: top,
            text: title,
        };

        let widest = list.items.iter().map(|item| natural_width(item).min(band.width)).max();
        let x = band.align(widest.unwrap_or(0), Align::Center);
        let rows = (1..).map(|offset| top.saturating_add(offset));
        let items = rows.zip(&list.items).map(|(y, item)| Item::new(item, x, y, band.width));
        Self {
            title: Some(title),
            items: items.collect(),
        }
    }
}

impl<'s> Item<'s> {
    /// Lays out the label and the entry of `item` side by side from column `x` of row `y`, cut to
    /// `room` columns in all.
    fn new(item: &'s ListItem, x: u16, y: u16, room: u16) -> Self {
        let mut label = Text::from_prose(&item.label);
        label.fit_on_one_line(room);
        let width = label.width();
        let mut entry = Text::from_prose(&item.entry);
        entry.fit_on_one_line(room.saturating_sub(width));
        Self {
            label: Some(Placed { text: label, x, y }),
            entry: Some(Placed {
                text: entry,
                x: x.saturating_add(width),
                y,
            }),
        }
    }
}

/// The rows that `lists` take up side by side: one for the titles, and one for each item of the
/// longest list.
pub fn height(lists: &[ListColumn]) -> u16 {
    let longest = lists.iter().map(|list| list.items.len()).max();
    longest.map_or(0, |longest| u16::try_from(longest).unwrap_or(u16::MAX).saturating_add(1))
}

/// The columns that the parts of `item` take up side by side, before any of them is cut.
fn natural_width(item: &ListItem) -> u16 {
    item.parts().map(prose_width).into_iter().fold(0, u16::saturating_add)
}
