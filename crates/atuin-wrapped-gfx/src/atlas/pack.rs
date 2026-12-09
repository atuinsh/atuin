//! Shelf packing of the atlas entries into `ATLAS_WIDTH` columns.

use super::ATLAS_MAX_HEIGHT;

/// Texels between neighbours, so no sample reaches the next entry.
const GAP: u32 = 1;

/// The top left of each `[w, h]` in `sizes`, tallest first along shelves, and the height used.
///
/// # Errors
/// The rows it needed when they pass `ATLAS_MAX_HEIGHT`; `u32::MAX` when an entry is wider
/// than `width`.
pub(super) fn pack(sizes: &[[u32; 2]], width: u32) -> Result<(Vec<[u32; 2]>, u32), u32> {
    if sizes.iter().any(|&[w, _]| w > width) {
        return Err(u32::MAX);
    }
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    // Stable, so equal heights keep their order and the layout is the same every build.
    order.sort_by_key(|&index| std::cmp::Reverse(sizes[index][1]));
    let mut places = vec![[0, 0]; sizes.len()];
    let mut shelf = Shelf::default();
    for index in order {
        places[index] = shelf.place(sizes[index], width);
    }
    let height = shelf.height();
    if height > ATLAS_MAX_HEIGHT {
        return Err(height);
    }
    Ok((places, height))
}

/// The shelf being filled: its top, its height so far and the next free column.
#[derive(Default)]
struct Shelf {
    top: u32,
    height: u32,
    x: u32,
}

impl Shelf {
    fn place(&mut self, [w, h]: [u32; 2], width: u32) -> [u32; 2] {
        if self.x.saturating_add(w) > width {
            self.top = self.height().saturating_add(GAP);
            self.height = 0;
            self.x = 0;
        }
        let at = [self.x, self.top];
        self.x = self.x.saturating_add(w).saturating_add(GAP);
        self.height = self.height.max(h);
        at
    }

    const fn height(&self) -> u32 {
        self.top.saturating_add(self.height)
    }
}
