//! Sixel palettes per scene, built on the player thread (design 09 §9.5).
//!
//! A scene's palette is built when the film enters it, unless the player already built it while
//! the scene before held still: the player builds the next scene's palette on the first tick
//! whose spec didn't change, so a scene change never waits. Palettes don't depend on the window
//! size, so a resize keeps them.

use std::collections::HashMap;
use std::num::NonZeroU16;

use crate::film::Film;
use crate::sixel::ScenePalette;

#[derive(Debug)]
pub(crate) struct Palettes {
    registers: NonZeroU16,
    built: HashMap<usize, ScenePalette>,
}

impl Palettes {
    pub(crate) fn new(registers: NonZeroU16) -> Self {
        Self {
            registers,
            built: HashMap::new(),
        }
    }

    /// Scene `index`'s palette, built now if it wasn't yet.
    pub(crate) fn get<F: Film>(&mut self, film: &mut F, index: usize) -> &ScenePalette {
        let registers = self.registers;
        self.built.entry(index).or_insert_with(|| film.palette(index, registers))
    }

    /// Builds the palette of the scene after `index`, if the film has one and it isn't built.
    pub(crate) fn prefetch<F: Film>(&mut self, film: &mut F, index: usize) {
        let next = index.saturating_add(1);
        if next >= film.scene_count() || self.built.contains_key(&next) {
            return;
        }
        let palette = film.palette(next, self.registers);
        self.built.insert(next, palette);
    }
}
