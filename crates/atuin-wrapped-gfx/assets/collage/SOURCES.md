# Collage sources

Every photo of the archetype collages, public domain or CC0 only: they ship inside atuin's MIT
binary. Shapes drawn by hand for this crate (clouds, stars, discs, watch hands, the lamp)
have no row; they are the crate's own.

Each `<card>/<element>.jpg` is the source cropped to its subject, scaled to a long side of at
most 512 px and greyed with ffmpeg (the toxic ex halves also padded with a white print border;
the five sleep cards share `sleep/`), then saved by libjpeg-turbo's `cjpeg` as a greyscale
progressive JPEG at quality 60; `<element>.svg` beside it is the cut line in the JPEG's pixels.
A test reads this table: one row per JPEG, its licence `Public domain` or `CC0`.

| Card | Element | Source | Author | Licence | Fetched |
|---|---|---|---|---|---|
| human-llm | adam | https://commons.wikimedia.org/wiki/File:Creation_of_Adam_(Michelangelo)_Detail.jpg | Michelangelo, The Creation of Adam (c. 1512) | Public domain (PD-Art, PD-old-auto-expired) | 2026-12-07 |
| human-llm | robot | https://images.nasa.gov/details/iss030e075367 | NASA, ISS Expedition 30 crew (ISS030-E-075367) | Public domain (NASA) | 2026-12-07 |
| symbiosis | robot | https://images.nasa.gov/details/jsc2010e112701 | NASA/JSC (JSC2010-E-112701), Michael Barratt shaking hands with Robonaut 2 | Public domain (NASA) | 2026-12-07 |
| symbiosis | human | https://images.nasa.gov/details/jsc2010e112701 | NASA/JSC (JSC2010-E-112701), the same photo | Public domain (NASA) | 2026-12-07 |
| prompt-engineer | typewriter | https://commons.wikimedia.org/wiki/File:Woodstock_typewriter,_1940s,_daylight.jpg | Cbaile19 | CC0 | 2026-12-07 |
| prompt-engineer | prompt | https://commons.wikimedia.org/wiki/File:Suggestions_and_comments_on_banana_growing_and_some_related_subjects,_Tela,_Honduras,_division_(IA_CAT10683966).pdf | United States Bureau of Plant Industry, a typed letter of 1927 (page 3) | Public domain (US government work) | 2026-12-07 |
| artisan | hand | https://commons.wikimedia.org/wiki/File:The_Swan_Pen.png | Anonymous, a Swan Pen advertisement in Bookseller & Stationer (1919) | Public domain | 2026-12-07 |
| artisan | ink | https://commons.wikimedia.org/wiki/File:Woodstock_typewriter,_1940s,_daylight.jpg | Cbaile19, the ink bottle beside the typewriter | CC0 | 2026-12-07 |
| agentmogged | typist | https://commons.wikimedia.org/wiki/File:Woman_with_Underwood_typewriter.jpg | Theodore C. Marceau, c. 1918 (Library of Congress) | Public domain (PD-old-auto-1923) | 2026-12-07 |
| agentmogged | elektro | https://commons.wikimedia.org/wiki/File:Senator_John_Heinz_History_Center_-_IMG_7802.JPG | Daderot, Elektro at the Heinz History Center (2010) | Public domain (PD-self) | 2026-12-07 |
| training-data | head | https://commons.wikimedia.org/wiki/File:Senator_John_Heinz_History_Center_-_IMG_7802.JPG | Daderot, Elektro at the Heinz History Center (2010) | Public domain (PD-self) | 2026-12-07 |
| training-data | jaw | https://commons.wikimedia.org/wiki/File:Senator_John_Heinz_History_Center_-_IMG_7802.JPG | Daderot, Elektro at the Heinz History Center (2010) | Public domain (PD-self) | 2026-12-07 |
| terminal-age | vt100 | https://commons.wikimedia.org/wiki/File:DEC_VT100_Terminal_(16131954383).jpg | Wolfgang Stief, DEC VT100 Terminal | CC0 | 2026-12-07 |
| terminal-age | cake | https://commons.wikimedia.org/wiki/File:Tim_Tams_and_Nuts_on_a_Birthday_Cake_With_Candles.jpg | Brassluff, Tim Tams and Nuts on a Birthday Cake With Candles | CC0 | 2026-12-07 |
| sleep | rabbit | https://commons.wikimedia.org/wiki/File:Alice_par_John_Tenniel_02.png | John Tenniel, the White Rabbit, Alice's Adventures in Wonderland (1865); the chain between his fist and cuff painted out | Public domain (PD-old-100) | 2026-12-07 |
| sleep | watch | https://commons.wikimedia.org/wiki/File:Eaton%27s_17-Jewelled_Adjusted_Nickel_Watch_1909.png | Anonymous, Eaton's catalogue (1909); the hands and the maker's mark painted out | Public domain (PD-anon-expired) | 2026-12-07 |
| sleep | moon | https://commons.wikimedia.org/wiki/File:Full_moon.jpeg | NASA/JPL/USGS, Galileo (PIA00405) | Public domain (NASA) | 2026-12-07 |
| sleep | sun | https://commons.wikimedia.org/wiki/File:17th_c_Sun_and_Moon_Engraved_Image,_hand-colored.jpg | Unknown engraver, a hand-coloured sun and moon | Public domain (17th century) | 2026-12-07 |
| torture-chamber | bust | https://images.nasa.gov/details/iss026e034307 | NASA, ISS Expedition 26 crew (ISS026-E-034307) | Public domain (NASA) | 2026-12-07 |
| grandmother | hat | https://www.flickr.com/photos/23506271@N06/6905411832 | Susan Dennis, "today's basket" | Public domain (Public Domain Mark 1.0) | 2026-12-07 |
| grandmother | yarn | https://www.flickr.com/photos/23506271@N06/6905411832 | Susan Dennis, "today's basket" | Public domain (Public Domain Mark 1.0) | 2026-12-07 |
| toxic-ex | human | https://www.flickr.com/photos/107480180@N03/50605138946 | W. Atkinson, Eastbourne, carte de visite (c. 1890s) | Public domain (Public Domain Mark 1.0) | 2026-12-07 |
| toxic-ex | robot | https://images.nasa.gov/details/iss026e034307 | NASA, ISS Expedition 26 crew (ISS026-E-034307) | Public domain (NASA) | 2026-12-07 |
| politician | handshake | https://images.nasa.gov/details/KSC-2010-4385 | NASA, Kennedy Space Center (KSC-2010-4385) | Public domain (NASA) | 2026-12-07 |
| politician | fingers | https://commons.wikimedia.org/wiki/File:Fingers_Crossed.jpg | Mjt16 (2009) | Public domain (PD-self) | 2026-12-07 |

## Cutting a new element

```sh
src=scratchpad/collage-src/<card>/<element>   # its own new directory per download
curl -A "atuin-wrapped-gfx-asset-fetch/0.1" -o "$src/source.jpg" "<the file's own URL>"
ffmpeg -i "$src/source.jpg" -vf "crop=W:H:X:Y,scale=512:-2:flags=lanczos,format=gray" \
  "$src/cut.pgm"
cjpeg -grayscale -quality 60 -optimize -progressive "$src/cut.pgm" \
  >assets/collage/<card>/<element>.jpg
```

Trace the cut line around the subject in the JPEG's pixels as one or more closed `<path>`s
(`M L H V C S Q Z`) or `<circle>`s in `<svg viewBox="0 0 w h">`, every subpath wound the same
way. Subpaths that overlap leave a torn seam where they cross, so a shape is one outline. A path
may run along the image's border where the subject leaves the frame. Add the element and its
view box size to `src/look/collage/assets.rs` and a row above, then refine against

```sh
cargo run --release -p atuin-wrapped-gfx --example studio -- stills <film.jsonl> --card <card> --at <ms> --size 1280x800 --out card.png
```
