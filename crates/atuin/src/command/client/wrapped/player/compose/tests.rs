use std::collections::BTreeSet;
use std::time::Duration;

use proptest::prelude::*;
use ratatui::layout::{Position, Rect};
use ratatui::style::Color;
use rstest::{fixture, rstest};

use super::composition::TimedEffect;
use super::layout::Band;
use super::{
    Appearance, Blocker, Composition, EffectKind, Playhead, TimedCell, box_inner, column_width,
    compose, compose_before,
};
use crate::command::client::wrapped::content::heading_art::{BlockArt, HEADING};
use crate::command::client::wrapped::content::logotype::LOGOTYPE;
use crate::command::client::wrapped::player::prose::{Prose, Role, prose};
use crate::command::client::wrapped::player::script::{
    Art, Choice, ChoiceOption, Columns, Cue, Engulf, Flood, ItemId, ListColumn, ListItem, ListPart,
    LogoForm, Quotation, Reveals, Step, Wrap,
};
use crate::command::client::wrapped::player::timing::{
    ART_LAND, ART_MARGIN, BEAT_LONG, BEAT_SHORT, CHAR, COLUMN_MAX_WIDTH, FLOOD, FRAME_DRAW, JITTER,
    LAND, LOGO_ROWS,
};

const PINK: Flood = Flood {
    background: Color::Rgb(255, 0, 128),
    foreground: Color::Black,
};

#[fixture]
fn screen() -> Rect {
    Rect::new(0, 0, 80, 24)
}

/// The time from `earlier` to `later`.
fn between(earlier: Duration, later: Duration) -> Duration {
    later.checked_sub(earlier).unwrap_or_else(|| panic!("{later:?} comes before {earlier:?}"))
}

fn line(template: &str) -> Step {
    Step::Line(Prose::parse(template, &[]))
}

fn option(label: &str, then: Vec<Step>) -> ChoiceOption {
    ChoiceOption {
        label: label.to_owned(),
        then,
        action: None,
    }
}

/// The cells that spell the ASCII `text` one after another.
fn spelled<'c>(composition: &'c Composition, text: &str) -> &'c [TimedCell] {
    composition
        .cells
        .windows(text.len())
        .find(|cells| {
            cells.iter().map(|cell| cell.symbol.as_str()).eq(text.split_inclusive(|_| true))
        })
        .unwrap_or_else(|| panic!("{text:?} isn't on the screen"))
}

fn symbols(composition: &Composition) -> Vec<&str> {
    composition.cells.iter().map(|cell| cell.symbol.as_str()).collect()
}

fn positions(cells: &[TimedCell]) -> Vec<Position> {
    cells.iter().map(|cell| Position::new(cell.x, cell.y)).collect()
}

/// The question from the totals scene, with arms of different heights.
fn guess() -> Vec<Step> {
    vec![
        line("In total, you ran **1,234** commands in 2026, or **3.4** a day."),
        Step::Boxed {
            prose: prose!("`git status`"),
            wrap: Wrap::Words,
        },
        line("How many do you think your *agents* ran?"),
        Step::Choice(Choice {
            options: vec![
                option("More", vec![
                    line("You got it!"),
                    line("Your agents ran **2.5x** more commands than you."),
                ]),
                option("Fewer", vec![line("Not quite.")]),
                option("Exactly the same", vec![line("Not quite."), Step::Blank, Step::Boxed {
                    prose: prose!("You ran **1,234** commands"),
                    wrap: Wrap::Words,
                }]),
            ],
        }),
        line("Archetype: |"),
        Step::Reveal {
            lead: None,
            prose: prose!("**Prompt Engineer**"),
            flood: None,
        },
    ]
}

#[rstest]
#[case::one_line(vec![line("Hello, world. How are you today?")])]
#[case::wrapped(vec![line(
    "You did a lot in the terminal this year, so here are some highlights that we picked \
     out for you, in no particular order."
)])]
#[case::several_steps(vec![
    Step::Heading(prose!("Top commands")),
    Step::Subtitle(prose!("Your most-run commands")),
    line("You ran `cargo` a lot."),
    Step::Boxed { prose: prose!("**4,021** times"), wrap: Wrap::Words },
])]
fn typing_times_increase(screen: Rect, #[case] steps: Vec<Step>) {
    let composition = compose(&steps, &[], screen);
    assert!(!composition.cells.is_empty());
    for pair in composition.cells.windows(2) {
        assert!(pair[0].at < pair[1].at, "{pair:#?}");
    }
}

#[rstest]
#[case::short("a|b", BEAT_SHORT)]
#[case::long("a||b", BEAT_LONG)]
fn beat_adds_pause(screen: Rect, #[case] template: &str, #[case] beat: Duration) {
    let composition = compose(&[line(template)], &[], screen);
    let [a, b] = composition.cells.as_slice() else {
        panic!("expected two cells: {:#?}", composition.cells);
    };
    assert_eq!([a.symbol.as_str(), b.symbol.as_str()], ["a", "b"]);
    assert!(b.at >= CHAR + beat, "{b:?}");
    assert!(between(a.at, b.at) >= beat, "{a:?} {b:?}");
}

#[rstest]
fn wait_for_key_splits_segments(screen: Rect) {
    let composition = compose(&[line("first"), Step::WaitForKey, line("second")], &[], screen);
    let blockers: Vec<_> = composition.segments.iter().map(|s| &s.blocker).collect();
    assert_eq!(blockers, [&Blocker::Key, &Blocker::End]);

    let first = spelled(&composition, "first");
    let second = spelled(&composition, "second");
    assert!(first.iter().all(|cell| cell.segment == 0));
    assert!(second.iter().all(|cell| cell.segment == 1));
    // Each segment's times start from the segment's own start.
    assert!(second[0].at < first[4].at);
    assert!(composition.segments[0].duration >= first[4].at);
    assert!(composition.segments[1].duration >= second[5].at);
    // Both segments are on the same screen.
    assert_eq!(second[0].y, first[0].y + 1);
}

#[rstest]
#[case::at_the_end(vec![line("first"), Step::WaitForKey])]
#[case::before_a_new_screen(vec![line("first"), Step::WaitForKey, Step::NewScreen])]
#[case::before_a_pause(vec![line("first"), Step::WaitForKey, Step::Pause(BEAT_LONG)])]
fn trailing_wait_for_key_ends_screen(screen: Rect, #[case] steps: Vec<Step>) {
    let composition = compose(&steps, &[], screen);
    let blockers: Vec<_> = composition.segments.iter().map(|s| &s.blocker).collect();
    assert_eq!(blockers, [&Blocker::End]);
}

#[rstest]
fn wait_for_key_before_content_keeps_its_segment(screen: Rect) {
    let steps = [line("first"), Step::WaitForKey, Step::Reveal {
        lead: None,
        prose: prose!("second"),
        flood: None,
    }];
    let composition = compose(&steps, &[], screen);
    let blockers: Vec<_> = composition.segments.iter().map(|s| &s.blocker).collect();
    assert_eq!(blockers, [&Blocker::Key, &Blocker::End]);
    // The reveal appears as soon as its segment starts.
    assert_eq!(spelled(&composition, "second")[0].at, Duration::ZERO);
}

#[rstest]
#[should_panic(expected = "a choice without options can't be answered")]
fn choice_without_options_panics(screen: Rect) {
    let _ = compose(&[Step::Choice(Choice { options: vec![] })], &[], screen);
}

#[rstest]
fn layout_is_final_before_reveal(screen: Rect, #[values(0, 1, 2)] answer: usize) {
    let unanswered = compose(&guess(), &[], screen);
    let answered = compose(&guess(), &[answer], screen);

    let before = |composition: &Composition| -> Vec<TimedCell> {
        composition.cells.iter().filter(|cell| cell.segment == 0).cloned().collect()
    };
    let unanswered_cells = before(&unanswered);
    let answered_cells = before(&answered);
    assert!(!unanswered_cells.is_empty());
    assert_eq!(positions(&unanswered_cells), positions(&answered_cells));
    let times = |cells: &[TimedCell]| -> Vec<Duration> { cells.iter().map(|c| c.at).collect() };
    assert_eq!(times(&unanswered_cells), times(&answered_cells));
    assert_eq!(unanswered.frames[..], answered.frames[..unanswered.frames.len()]);
    assert_eq!(unanswered.segments[0], answered.segments[0]);
}

#[rstest]
fn choice_reserves_tallest_arm(screen: Rect) {
    let steps = [
        line("Pick one"),
        Step::Choice(Choice {
            options: vec![
                option("Short", vec![line("one")]),
                option("Tall", ["one", "two", "three", "four", "five"].map(line).into()),
            ],
        }),
    ];
    // One row for the question, one for the options and five for the tallest arm.
    let top = (screen.height - 7) / 2;
    for answers in [&[][..], &[0], &[1]] {
        let composition = compose(&steps, answers, screen);
        assert_eq!(spelled(&composition, "Pick one")[0].y, top, "{answers:?}");
    }
    let tall = compose(&steps, &[1], screen);
    assert_eq!(spelled(&tall, "five")[0].y, top + 6);
}

/// A screen that an engulf follows ends with the prompt that names what the engulf reveals, one
/// blank row below the last line and centered like the lines. The screen is centered with the
/// prompt, and the prompt's rows stay reserved while a choice waits, so that answering the choice
/// moves nothing that is on the screen.
#[rstest]
fn reveal_prompt_ends_the_screen(screen: Rect) {
    let engulf = Engulf {
        flood: PINK,
        reveals: Reveals::Archetype,
    };
    let steps = [
        line("Choose"),
        Step::Choice(Choice {
            options: vec![
                option("Short", vec![line("one")]),
                option("Tall", ["one", "two", "three"].map(line).into()),
            ],
        }),
    ];
    // One row for the question, one for the options, three for the tallest arm, and two for the
    // prompt.
    let top = (screen.height - 7) / 2;
    for answers in [&[][..], &[0], &[1]] {
        let composition = compose_before(&steps, answers, Some(engulf), screen);
        assert_eq!(spelled(&composition, "Choose")[0].y, top, "{answers:?}");
    }
    assert_eq!(compose_before(&steps, &[], Some(engulf), screen).reveal_prompt, None);

    let short = compose_before(&steps, &[0], Some(engulf), screen);
    let prompt = short.reveal_prompt.expect("the answered screen ends with the prompt");
    assert_eq!(prompt.text, Reveals::Archetype.prompt());
    assert_eq!(prompt.flood, PINK);
    assert_eq!(prompt.rect.y, spelled(&short, "one")[0].y + 2);
    let width = u16::try_from(prompt.text.len()).unwrap();
    assert_eq!(prompt.rect, Rect::new((screen.width - width) / 2, prompt.rect.y, width, 1));
    assert_eq!(compose(&steps, &[0], screen).reveal_prompt, None);
}

#[rstest]
fn answered_choice_continues_with_selected_then(screen: Rect) {
    let composition = compose(&guess(), &[1], screen);
    let Some(Blocker::Choice { options, .. }) = composition.segments.first().map(|s| &s.blocker)
    else {
        panic!("the first segment ends at the choice: {:#?}", composition.segments);
    };
    assert_eq!(options.len(), 3);
    assert_eq!(composition.segments[1].blocker, Blocker::End);

    let fewer = spelled(&composition, "Fewer");
    assert!(fewer.iter().all(|cell| cell.role == Role::Emphasis));
    assert!(spelled(&composition, "More").iter().all(|cell| cell.role == Role::Muted));

    let answer = spelled(&composition, "Not quite.");
    assert!(answer.iter().all(|cell| cell.segment == 1));
    assert_eq!(answer[0].y, options[1].y + 1);
    assert!(!symbols(&composition).concat().contains("You got it!"));
    assert!(symbols(&composition).concat().contains("Prompt Engineer"));
}

#[rstest]
fn unanswered_choice_ends_screen(screen: Rect) {
    let composition = compose(&guess(), &[], screen);
    let [segment] = composition.segments.as_slice() else {
        panic!("expected one segment: {:#?}", composition.segments);
    };
    let Blocker::Choice { options, .. } = &segment.blocker else {
        panic!("expected a choice: {segment:?}");
    };
    // The options sit side by side on one row, and each one covers its label.
    assert_eq!(options.len(), 3);
    assert!(options.iter().all(|rect| rect.y == options[0].y && rect.height == 1));
    assert!(options.windows(2).all(|pair| pair[0].right() < pair[1].x));
    for (rect, label) in options.iter().zip(["More", "Fewer", "Exactly the same"]) {
        let cells = spelled(&composition, label);
        assert!(cells.iter().all(|cell| rect.contains(Position::new(cell.x, cell.y))));
        assert_eq!(cells[0].role, Role::Plain);
    }
    assert!(!symbols(&composition).concat().contains("Archetype"));
}

#[rstest]
#[case::emoji("🐢 ok", &["🐢", "", " ", "o", "k"])]
#[case::cjk("世界", &["世", "", "界", ""])]
#[case::combining_accent("e\u{301}t", &["e\u{301}", "t"])]
fn wide_graphemes_occupy_two_cells(screen: Rect, #[case] text: &str, #[case] expected: &[&str]) {
    let composition = compose(&[Step::Line(Prose::parse(text, &[]))], &[], screen);
    assert_eq!(symbols(&composition), expected);
    let first = &composition.cells[0];
    for (offset, cell) in (0..).zip(&composition.cells) {
        assert_eq!(Position::new(cell.x, cell.y), Position::new(first.x + offset, first.y));
    }
    // A wide grapheme appears at once, along with the cell that it covers.
    for pair in composition.cells.windows(2) {
        if pair[1].symbol.is_empty() {
            assert_eq!(pair[0].at, pair[1].at);
        }
    }
}

#[rstest]
#[case::words(
    "docker run --rm -it -v \"$PWD:/src\" -w /src --env-file .env.production \
     ghcr.io/example/builder:latest make release "
)]
#[case::one_word("0123456789abcdefghijklmnopqrstuvwxyz")]
fn long_values_wrap_within_column(screen: Rect, #[case] pattern: &str) {
    let command: String = pattern.chars().cycle().take(280).collect();
    let composition = compose(
        &[Step::Boxed {
            prose: prose!("`{c}`", c = command),
            wrap: Wrap::Words,
        }],
        &[],
        screen,
    );

    let column = Rect::new((screen.width - COLUMN_MAX_WIDTH) / 2, 0, COLUMN_MAX_WIDTH, 24);
    let [frame] = composition.frames.as_slice() else {
        panic!("expected one frame: {:#?}", composition.frames);
    };
    let frame = frame.rect;
    assert!(frame.x >= column.x && frame.right() <= column.right(), "{frame:?}");
    assert!(frame.height > 3, "the command wraps: {frame:?}");
    // The text sits inside the frame and its padding.
    for cell in &composition.cells {
        assert!(cell.x >= frame.x + 2 && cell.x < frame.right() - 2, "{cell:?} {frame:?}");
        assert!(cell.y > frame.y && cell.y < frame.bottom() - 1, "{cell:?} {frame:?}");
    }
    // Every grapheme is on the screen in order, except the spaces where lines break.
    let shown = symbols(&composition).concat().replace(' ', "");
    assert_eq!(shown, command.replace(' ', ""));
}

/// A list item whose label is `~{rank}.~ `, and whose entry is `text` followed by `text` in
/// uppercase.
fn item(rank: usize, text: &str) -> ListItem {
    ListItem {
        label: prose!("~{n}.~ ", n = rank),
        entry: prose!("`{code}` **{value}**", code = text, value = text.to_uppercase()),
    }
}

fn list(title: &str, entries: &[&str]) -> ListColumn {
    ListColumn {
        title: Prose::parse(title, &[]),
        items: (1..).zip(entries).map(|(rank, entry)| item(rank, entry)).collect(),
    }
}

/// Two lists, "You" with the entries "ab" and "cd", and "Agents" with the entry "ef".
fn two_lists(cues: Vec<Cue>) -> Step {
    Step::Columns(Columns {
        lists: vec![list("You", &["ab", "cd"]), list("Agents", &["ef"])],
        cues,
    })
}

const fn at(list: usize, item: usize) -> ItemId {
    ItemId { list, item }
}

/// Whether every cell appears at once, at the same time.
fn whole(cells: &[TimedCell]) -> bool {
    cells.iter().all(|cell| cell.appearance == Appearance::Shown && cell.at == cells[0].at)
}

/// Whether the cells appear one at a time, as if they were being typed.
fn typed(cells: &[TimedCell]) -> bool {
    let one_by_one = cells.windows(2).all(|pair| pair[0].at < pair[1].at);
    one_by_one && cells.iter().all(|cell| cell.appearance == Appearance::Typed)
}

#[rstest]
fn columns_reveal_parts_in_cue_order(screen: Rect) {
    let cues = vec![
        Cue::Type(ListPart::Title { list: 1 }),
        Cue::Pause(BEAT_SHORT),
        Cue::Show(ListPart::Label(at(0, 1))),
        Cue::Type(ListPart::Entry(at(1, 0))),
        Cue::Show(ListPart::Entry(at(0, 1))),
        Cue::Pause(BEAT_LONG),
        Cue::Type(ListPart::Title { list: 0 }),
    ];
    let composition = compose(&[two_lists(cues)], &[], screen);

    // The cued parts, and then the rest in the order of the lists.
    assert_eq!(symbols(&composition).concat(), "Agents2. ef EFcd CDYou1. ab AB1. ");
    let agents = spelled(&composition, "Agents");
    let label = spelled(&composition, "2.");
    let typed_entry = spelled(&composition, "ef EF");
    let shown_entry = spelled(&composition, "cd CD");
    let you = spelled(&composition, "You");
    assert!(typed(agents) && typed(typed_entry) && typed(you));
    assert!(whole(label) && whole(shown_entry));
    assert_eq!(between(agents[5].at, label[0].at), BEAT_SHORT);
    assert!(between(label[0].at, typed_entry[0].at) <= CHAR.mul_f64(1.0 + JITTER));
    assert_eq!(shown_entry[0].at, typed_entry[4].at);
    assert!(between(shown_entry[0].at, you[0].at) >= BEAT_LONG + CHAR.mul_f64(1.0 - JITTER));
    let rest = &composition.cells[spelled_end(&composition, "You")..];
    assert!(whole(rest), "{rest:#?}");
    assert_eq!(rest[0].at, you[2].at);
}

/// The index just past the cells that spell `text`.
fn spelled_end(composition: &Composition, text: &str) -> usize {
    let cells = spelled(composition, text);
    let start = composition.cells.iter().position(|cell| cell == &cells[0]).expect("spelled");
    start + cells.len()
}

#[rstest]
#[case::no_cues(vec![], Duration::ZERO)]
#[case::a_pause(vec![Cue::Pause(BEAT_LONG)], BEAT_LONG)]
fn uncued_parts_appear_after_the_cues(
    screen: Rect,
    #[case] cues: Vec<Cue>,
    #[case] after: Duration,
) {
    let composition = compose(&[two_lists(cues)], &[], screen);
    assert_eq!(symbols(&composition).concat(), "You1. ab AB2. cd CDAgents1. ef EF");
    assert!(whole(&composition.cells), "{:#?}", composition.cells);
    assert_eq!(composition.cells[0].at, after);
}

/// A part appears at the first cue that names it, and the lists ignore cues for parts that they
/// don't have. Pauses still wait.
#[rstest]
fn a_part_appears_at_its_first_cue(screen: Rect) {
    let cues = vec![
        Cue::Type(ListPart::Entry(at(0, 0))),
        Cue::Pause(BEAT_LONG),
        Cue::Show(ListPart::Entry(at(0, 0))),
        Cue::Show(ListPart::Label(at(5, 0))),
        Cue::Type(ListPart::Title { list: 9 }),
        Cue::Type(ListPart::Entry(at(1, 3))),
    ];
    let composition = compose(&[two_lists(cues)], &[], screen);
    assert_eq!(symbols(&composition).concat(), "ab ABYou1. 2. cd CDAgents1. ef EF");
    let entry = spelled(&composition, "ab AB");
    assert!(typed(entry));
    let rest = &composition.cells[5..];
    assert!(whole(rest), "{rest:#?}");
    assert_eq!(between(entry[4].at, rest[0].at), BEAT_LONG);
}

/// The lists sit side by side, each centered in its half of the column, with the first item at
/// the top. The cues change only when the parts appear.
#[rstest]
fn columns_lay_out_before_the_reveal(screen: Rect) {
    let countdown = vec![
        Cue::Type(ListPart::Title { list: 0 }),
        Cue::Type(ListPart::Title { list: 1 }),
        Cue::Show(ListPart::Label(at(0, 1))),
        Cue::Type(ListPart::Entry(at(0, 1))),
        Cue::Show(ListPart::Entry(at(1, 0))),
    ];
    let layout = |cues: Vec<Cue>| -> Vec<TimedCell> {
        let mut cells = compose(&[two_lists(cues)], &[], screen).cells;
        for cell in &mut cells {
            cell.appearance = Appearance::Shown;
            cell.at = Duration::ZERO;
        }
        cells.sort_by_key(|cell| (cell.y, cell.x));
        cells
    };
    assert_eq!(layout(countdown), layout(Vec::new()));

    let composition = compose(&[two_lists(Vec::new())], &[], screen);
    let you = &spelled(&composition, "You")[0];
    let agents = &spelled(&composition, "Agents")[0];
    let first = &spelled(&composition, "1. ab AB")[0];
    let second = &spelled(&composition, "2. cd CD")[0];
    let other = &spelled(&composition, "1. ef EF")[0];
    // At 80 columns, the halves of the column are 34 columns wide, at columns 4 and 42.
    let positions = [you, agents, first, second, other].map(|cell| Position::new(cell.x, cell.y));
    let top = you.y;
    assert_eq!(positions, [
        Position::new(4 + (34 - 3) / 2, top),
        Position::new(42 + (34 - 6) / 2, top),
        Position::new(4 + (34 - 8) / 2, top + 1),
        Position::new(4 + (34 - 8) / 2, top + 2),
        Position::new(42 + (34 - 8) / 2, top + 1),
    ]);
}

#[rstest]
fn flood_effect_covers_area(
    #[values(Rect::new(0, 0, 80, 24), Rect::new(3, 2, 100, 30))] area: Rect,
    #[values(None, Some(PINK))] flood: Option<Flood>,
) {
    let composition = compose(
        &[line("Archetype: |"), Step::Reveal {
            lead: None,
            prose: prose!("**Night Owl**"),
            flood,
        }],
        &[],
        area,
    );
    let name = spelled(&composition, "Night Owl");
    let at = name[0].at;
    assert!(name.iter().all(|cell| cell.at == at), "{name:#?}");

    let land = composition
        .effects
        .iter()
        .find(|effect| effect.kind == EffectKind::Land(LAND))
        .expect("the reveal lands");
    assert_eq!(land.at, at);
    assert!(name.iter().all(|cell| land.area.contains(Position::new(cell.x, cell.y))));

    let floods: Vec<&TimedEffect> = composition
        .effects
        .iter()
        .filter(|effect| matches!(effect.kind, EffectKind::Flood(_)))
        .collect();
    match flood {
        Some(flood) => assert_eq!(floods, [&TimedEffect {
            kind: EffectKind::Flood(flood),
            area,
            segment: 0,
            at,
        }]),
        None => assert_eq!(floods, Vec::<&TimedEffect>::new()),
    }
}

/// A reveal with a lead types the lead, waits for the lead's beat, and then lands the rest of the
/// lead's line at once.
#[rstest]
fn a_reveal_continues_the_line_of_its_lead(screen: Rect) {
    let composition = compose(
        &[Step::Reveal {
            lead: Some(prose!("Your terminal age is |")),
            prose: prose!("**42**."),
            flood: None,
        }],
        &[],
        screen,
    );

    let line = spelled(&composition, "Your terminal age is 42.");
    assert!(line.iter().all(|cell| cell.y == line[0].y), "{line:#?}");
    assert!(line.windows(2).all(|pair| pair[1].x == pair[0].x + 1), "{line:#?}");
    assert_eq!(line[0].x, (screen.width - 24) / 2);
    let (lead, revealed) = line.split_at(21);
    assert!(lead.iter().all(|cell| cell.appearance == Appearance::Typed));
    assert!(lead.windows(2).all(|pair| pair[0].at < pair[1].at));
    let at = revealed[0].at;
    assert!(revealed.iter().all(|cell| cell.at == at && cell.appearance == Appearance::Shown));
    assert!(between(lead[20].at, at) >= BEAT_SHORT);

    let lands: Vec<&TimedEffect> =
        composition.effects.iter().filter(|effect| effect.kind == EffectKind::Land(LAND)).collect();
    assert_eq!(lands, [&TimedEffect {
        kind: EffectKind::Land(LAND),
        area: Rect::new(revealed[0].x, revealed[0].y, 3, 1),
        segment: 0,
        at,
    }]);
}

/// The reveal lands every cell that it shows, and none of the cells of its lead, even when the
/// lead and the reveal wrap onto several lines.
#[rstest]
fn a_reveal_lands_only_itself(#[values(14, 20, 30, 80)] width: u16) {
    let composition = compose(
        &[Step::Reveal {
            lead: Some(prose!("The words that type before the reveal |")),
            prose: prose!("**land on the same line**"),
            flood: None,
        }],
        &[],
        Rect::new(0, 0, width, 24),
    );

    let lands = composition.effects.iter().filter(|e| e.kind == EffectKind::Land(LAND));
    let landed = |cell: &TimedCell| {
        let position = Position::new(cell.x, cell.y);
        lands.clone().any(|land| land.area.contains(position))
    };
    let appearing = |appearance| {
        let cells = composition.cells.iter();
        cells.filter(move |cell| cell.appearance == appearance && !cell.symbol.trim().is_empty())
    };
    assert_eq!(appearing(Appearance::Shown).count(), 17);
    assert_eq!(appearing(Appearance::Typed).count(), 31);
    assert!(appearing(Appearance::Shown).all(landed), "{composition:#?}");
    assert!(!appearing(Appearance::Typed).any(landed), "{composition:#?}");
}

/// A screen that a flood engulfs shows on the flood from its start, wherever its text sits, and
/// holds the bare flood for a beat before its text starts.
#[rstest]
fn engulfed_screen_starts_on_the_bare_flood(
    #[values(Rect::new(0, 0, 80, 24), Rect::new(3, 2, 100, 30))] area: Rect,
) {
    let engulf = Engulf {
        flood: PINK,
        reveals: Reveals::Archetype,
    };
    let composition = compose(&[Step::Engulf(engulf), line("Archetype:")], &[], area);
    assert_eq!(composition.effects, [TimedEffect {
        kind: EffectKind::Flooded(PINK),
        area,
        segment: 0,
        at: Duration::ZERO,
    }]);
    let first = &composition.cells[0];
    assert_eq!(first.symbol, "A");
    assert!(first.at >= BEAT_SHORT + CHAR.mul_f64(1.0 - JITTER), "{first:?}");
}

#[rstest]
fn boxed_frame_precedes_text(screen: Rect) {
    let composition = compose(
        &[Step::Boxed {
            prose: prose!("`git push`"),
            wrap: Wrap::Words,
        }],
        &[],
        screen,
    );
    let [frame] = composition.frames.as_slice() else {
        panic!("expected one frame: {:#?}", composition.frames);
    };
    let text = spelled(&composition, "git push");
    // A border and one column of padding on each side.
    assert_eq!(frame.rect.width, 8 + 4);
    assert_eq!(frame.rect.height, 3);
    assert_eq!(
        Position::new(text[0].x, text[0].y),
        Position::new(frame.rect.x + 2, frame.rect.y + 1)
    );
    assert!(text[0].at >= frame.at + FRAME_DRAW);
}

fn quotation(words: &str) -> Step {
    Step::Quote(Quotation {
        words: prose!("{w}", w = words),
        attribution: prose!("~— You, March 3~"),
        accent: PINK.background,
    })
}

/// The rows that the quoted words take up.
fn quoted_rows(composition: &Composition) -> BTreeSet<u16> {
    composition.cells.iter().filter(|cell| cell.role == Role::Quoted).map(|cell| cell.y).collect()
}

fn bars(composition: &Composition) -> Vec<&TimedCell> {
    composition.cells.iter().filter(|cell| cell.symbol == "▎").collect()
}

/// The words of a quotation are italic, with a bar in the accent color beside each of their rows,
/// wrapped rows included. The attribution starts in the column of the words, without a bar.
#[rstest]
fn quote_has_a_bar_beside_each_row_of_its_words(screen: Rect) {
    let words = "word ".repeat(30);
    let composition = compose(&[quotation(words.trim_end())], &[], screen);

    let rows = quoted_rows(&composition);
    assert!(rows.len() > 1, "the words wrap: {rows:?}");
    let bars = bars(&composition);
    assert_eq!(bars.iter().map(|bar| bar.y).collect::<BTreeSet<_>>(), rows);
    let left = bars[0].x;
    for bar in &bars {
        assert_eq!((bar.x, bar.role), (left, Role::Accent(PINK.background)), "{bar:?}");
    }
    for &row in &rows {
        let words = composition.cells.iter().filter(|cell| cell.y == row && cell.symbol != "▎");
        assert!(words.clone().all(|cell| cell.role == Role::Quoted), "row {row}");
        assert_eq!(words.map(|cell| cell.x).min(), Some(left + 2), "row {row}");
    }

    let dash = composition.cells.iter().find(|cell| cell.symbol == "—").expect("an attribution");
    let last = rows.last().copied().unwrap_or_default();
    assert_eq!(Position::new(dash.x, dash.y), Position::new(left + 2, last + 1));
    let attribution = composition.cells.iter().filter(|cell| cell.y == dash.y);
    assert!(attribution.clone().all(|cell| cell.role == Role::Muted));
    assert_eq!(attribution.count(), "— You, March 3".chars().count());
}

/// A quotation's bar, words and attribution are centered together in the column.
#[rstest]
fn quote_is_centered_with_its_bar(screen: Rect) {
    let composition = compose(&[quotation("hi")], &[], screen);

    // The attribution, "— You, March 3", is wider than the words, and the bar and its gap take up
    // two more columns.
    let width = 14 + 2;
    let column = Band::column(screen);
    assert_eq!(bars(&composition)[0].x, column.x + (column.width - width) / 2);
}

/// Each row's bar appears with the first word of the row, and appears at once.
#[rstest]
fn quote_bar_appears_with_its_row(screen: Rect) {
    let words = "word ".repeat(30);
    let composition = compose(&[line("before"), quotation(words.trim_end())], &[], screen);

    for bar in bars(&composition) {
        let first = composition
            .cells
            .iter()
            .find(|cell| cell.y == bar.y && cell.role == Role::Quoted)
            .unwrap_or_else(|| panic!("row {} has words", bar.y));
        assert_eq!(bar.at, first.at, "{bar:?}");
        assert_eq!(bar.appearance, Appearance::Shown, "{bar:?}");
    }
    let before = spelled(&composition, "before");
    assert!(before.iter().all(|cell| cell.at <= bars(&composition)[0].at));
}

#[rstest]
fn heading_is_spaced_uppercase(screen: Rect) {
    let composition = compose(&[Step::Heading(prose!("Top cmds"))], &[], screen);
    assert_eq!(symbols(&composition), ["T", "O", "P", " ", "C", "M", "D", "S"]);
    let first = &composition.cells[0];
    for (step, cell) in (0..).zip(&composition.cells) {
        assert_eq!(cell.x, first.x + 2 * step);
        assert_eq!(cell.role, Role::Emphasis);
    }
    // "T O P   C M D S" is 15 columns wide.
    assert_eq!(first.x, (screen.width - 15) / 2);
}

#[rstest]
fn subtitle_is_muted(screen: Rect) {
    let composition = compose(&[Step::Subtitle(prose!("Top: `ls`"))], &[], screen);
    let roles: Vec<Role> = composition.cells.iter().map(|cell| cell.role).collect();
    assert_eq!(roles, [[Role::Muted; 5].as_slice(), &[Role::Code; 2]].concat());
}

#[rstest]
#[case::line(line("middle"), 1)]
#[case::heading(Step::Heading(prose!("middle")), 1)]
#[case::boxed(Step::Boxed { prose: prose!("middle"), wrap: Wrap::Words }, 3)]
#[case::reveal(Step::Reveal { lead: None, prose: prose!("middle"), flood: None }, 1)]
#[case::reveal_after_a_long_lead(Step::Reveal {
    lead: Some(prose!("This lead is long enough that the reveal after it wraps onto |")),
    prose: prose!("**a second line**"),
    flood: None,
}, 2)]
#[case::blank(Step::Blank, 1)]
#[case::quote(quotation("middle"), 2)]
#[case::pause(Step::Pause(BEAT_SHORT), 0)]
#[case::columns(Step::Columns(Columns {
    lists: vec![list("title", &["one", "two"])],
    cues: Vec::new(),
}), 3)]
fn screen_is_centered_vertically(screen: Rect, #[case] middle: Step, #[case] rows: u16) {
    let composition = compose(&[line("top"), middle, line("bottom")], &[], screen);
    let top = spelled(&composition, "top")[0].y;
    let bottom = spelled(&composition, "bottom")[0].y;
    assert_eq!(bottom - top, rows + 1);
    assert_eq!(top, (screen.height - (rows + 2)) / 2);
}

#[rstest]
#[case::flood(Some(PINK), FLOOD)]
#[case::no_flood(None, LAND)]
fn reveal_lasts_until_its_effects_finish(
    screen: Rect,
    #[case] flood: Option<Flood>,
    #[case] effects: Duration,
) {
    let composition = compose(
        &[Step::Reveal {
            lead: None,
            prose: prose!("Night Owl"),
            flood,
        }],
        &[],
        screen,
    );
    let at = spelled(&composition, "Night Owl")[0].at;
    assert_eq!(composition.segments[0].duration, at + effects);
    assert!(composition.effects.iter().all(|effect| effect.at == at));
}

#[rstest]
fn pause_delays_the_next_line(screen: Rect) {
    let pause = Duration::from_secs(1);
    let composition = compose(&[line("a"), Step::Pause(pause), line("b")], &[], screen);
    let gap = between(spelled(&composition, "a")[0].at, spelled(&composition, "b")[0].at);
    assert!(gap >= pause + CHAR.mul_f64(1.0 - JITTER), "{gap:?}");
    assert!(gap <= pause + CHAR.mul_f64(1.0 + JITTER), "{gap:?}");
}

#[rstest]
fn pause_delays_the_next_reveal(screen: Rect) {
    let pause = Duration::from_secs(1);
    let steps = [Step::Pause(pause), Step::Reveal {
        lead: None,
        prose: prose!("now"),
        flood: None,
    }];
    let composition = compose(&steps, &[], screen);
    assert_eq!(spelled(&composition, "now")[0].at, pause);
}

#[rstest]
fn logo_image_reserves_its_rows(screen: Rect) {
    let steps = [line("above"), Step::Art(Art::Logo(LogoForm::IMAGE)), line("below")];
    let composition = compose(&steps, &[], screen);
    let logo = composition.logo.expect("the screen shows the logo image");
    let above = spelled(&composition, "above")[0].clone();
    let below = spelled(&composition, "below")[0].clone();
    assert_eq!(logo.rect.height, LOGO_ROWS);
    assert_eq!(logo.rect.y, above.y + 1);
    assert_eq!(below.y, logo.rect.bottom());
    // The screen keeps the image's own cells free, centered: at 80 × 24, the logo of
    // 1000 × 266 pixels in cells of 10 × 20 pixels takes up 38 columns.
    assert_eq!(logo.rect.width, 38);
    assert_eq!(logo.rect.x, (screen.width - logo.rect.width) / 2);
    // The image appears at once, after the line above it, and holds up nothing after it.
    assert_eq!(logo.segment, 0);
    assert!(logo.at >= above.at && logo.at < below.at, "{logo:?}");
    assert!(between(logo.at, below.at) <= CHAR.mul_f64(1.0 + JITTER), "{logo:?} {below:?}");
    assert!(composition.effects.is_empty(), "{:?}", composition.effects);
}

/// The cells of `composition` inside `area`.
fn art_cells(composition: &Composition, area: Rect) -> Vec<&TimedCell> {
    composition.cells.iter().filter(|cell| area.contains((cell.x, cell.y).into())).collect()
}

/// The marks of `art`, which are its characters other than spaces.
fn marks(art: &BlockArt) -> usize {
    art.rows.iter().flat_map(|row| row.chars()).filter(|&c| c != ' ').count()
}

#[rstest]
fn logotype_shows_at_once(screen: Rect) {
    let composition = compose(&[Step::Art(Art::Logo(LogoForm::Text)), line("after")], &[], screen);
    assert_eq!(composition.logo, None);
    assert_eq!(composition.effects, []);
    let logotype = composition.logotype.expect("the screen shows the logotype");
    assert_eq!(logotype.art, &LOGOTYPE);
    assert_eq!((logotype.segment, logotype.at), (0, Duration::ZERO));
    assert_eq!(logotype.rect.x, (screen.width - LOGOTYPE.width) / 2);
    assert_eq!(logotype.rect.width, LOGOTYPE.width);
    assert_eq!(usize::from(logotype.rect.height), LOGOTYPE.truecolor.glyphs.len());
    // The logotype draws its own cells, and the next line starts below it.
    assert_eq!(art_cells(&composition, logotype.rect), Vec::<&TimedCell>::new());
    assert_eq!(spelled(&composition, "after")[0].y, logotype.rect.bottom());
    // The next line starts as it would on a screen without the logotype.
    let alone = compose(&[line("after")], &[], screen);
    assert_eq!(spelled(&composition, "after")[0].at, spelled(&alone, "after")[0].at);
}

#[rstest]
fn heading_art_lands_and_shimmers() {
    let area = Rect::new(0, 0, 120, 40);
    let composition = compose(&[Step::Art(Art::Heading), line("after")], &[], area);
    let [land, shimmer] = composition.effects.as_slice() else {
        panic!("{:?}", composition.effects);
    };
    assert_eq!(land.kind, EffectKind::Land(ART_LAND));
    assert_eq!(shimmer.kind, EffectKind::Shimmer);
    assert_eq!(land.area, shimmer.area);
    assert_eq!(land.at, shimmer.at);
    assert_eq!(land.area.width, HEADING.width);
    assert_eq!(usize::from(land.area.height), HEADING.rows.len());
    assert_eq!(land.area.x, (area.width - HEADING.width) / 2);

    let art = art_cells(&composition, land.area);
    assert_eq!(art.len(), marks(&HEADING));
    assert!(art.iter().all(|cell| cell.at == land.at && cell.role == Role::Emphasis));
    // The next line waits for the landing.
    assert!(spelled(&composition, "after")[0].at >= land.at + ART_LAND);
}

#[rstest]
#[case::heading_art(vec![line("before"), Step::Art(Art::Heading)], true)]
#[case::flood(vec![Step::Reveal { lead: None, prose: prose!("Big"), flood: Some(PINK) }], false)]
#[case::text(vec![line("still")], false)]
fn only_the_shimmer_loops(screen: Rect, #[case] steps: Vec<Step>, #[case] loops: bool) {
    let composition = compose(&steps, &[], screen);
    let long_after = Playhead {
        segment: 0,
        elapsed: Duration::from_secs(60),
    };
    assert_eq!(composition.has_looping_effects(&long_after), loops);
}

/// The shimmer moves from its start to the end of its segment. A later segment shows the shimmer
/// still, so the shimmer doesn't count as moving there.
#[rstest]
fn looping_effects_move_only_in_their_segment(screen: Rect) {
    let steps = [line("before"), Step::Art(Art::Heading), Step::WaitForKey, line("after")];
    let composition = compose(&steps, &[], screen);
    let shimmer = composition
        .effects
        .iter()
        .find(|effect| effect.kind == EffectKind::Shimmer)
        .expect("the heading shimmers");
    let at = |elapsed| Playhead {
        segment: shimmer.segment,
        elapsed,
    };
    let just_before = shimmer.at.checked_sub(Duration::from_millis(1)).expect("a line comes first");
    assert!(!composition.has_looping_effects(&at(just_before)));
    assert!(composition.has_looping_effects(&at(shimmer.at)));
    assert!(composition.has_looping_effects(&at(Duration::from_secs(60))));
    let next_segment = Playhead {
        segment: shimmer.segment + 1,
        elapsed: Duration::from_secs(60),
    };
    assert!(!composition.has_looping_effects(&next_segment));
}

#[rstest]
fn narrow_heading_is_spaced_letters() {
    let screen = Rect::new(0, 0, HEADING.width + 2 * ART_MARGIN - 1, 24);
    let composition = compose(&[Step::Art(Art::Heading)], &[], screen);
    let cells = spelled(&composition, "WRAPPED");
    assert!(cells.iter().all(|cell| cell.at == cells[0].at), "the heading lands at once");
    assert!(cells.iter().all(|cell| cell.role == Role::Emphasis));
    // "W R A P P E D" is 13 columns wide.
    assert_eq!(cells[0].x, (screen.width - 13) / 2);
    assert_eq!(cells.last().unwrap().x, cells[0].x + 12);
    let kinds: Vec<EffectKind> = composition.effects.iter().map(|effect| effect.kind).collect();
    assert_eq!(kinds, [EffectKind::Land(ART_LAND), EffectKind::Shimmer]);
    assert_eq!(composition.effects[0].area.y, cells[0].y);
    assert_eq!(composition.effects[0].area.height, 1);
}

fn timeline(composition: &Composition) -> Vec<TimedCell> {
    composition
        .cells
        .iter()
        .filter(|cell| cell.symbol != " ")
        .map(|cell| TimedCell {
            x: 0,
            y: 0,
            ..cell.clone()
        })
        .collect()
}

/// At 50 columns, the lines wrap differently from the wider screens, and the spaces where they
/// wrap leave the screen.
#[rstest]
fn times_do_not_depend_on_width(#[values(50, 80, 120)] width: u16) {
    let wide = compose(&guess(), &[2], Rect::new(0, 0, 100, 30));
    let composition = compose(&guess(), &[2], Rect::new(0, 0, width, 30));
    assert_eq!(timeline(&composition), timeline(&wide));
    let durations =
        |c: &Composition| -> Vec<Duration> { c.segments.iter().map(|s| s.duration).collect() };
    assert_eq!(durations(&composition), durations(&wide));
}

/// The command boxed with its rows broken as `wrap` says, as strings of the cells of each row.
fn boxed_rows(command: &str, wrap: Wrap, screen: Rect) -> Vec<String> {
    let step = Step::Boxed {
        prose: prose!("`{c}`", c = command),
        wrap,
    };
    let composition = compose(&[step], &[], screen);
    let mut rows: Vec<String> = Vec::new();
    let top = composition.cells.iter().map(|cell| cell.y).min().unwrap_or(0);
    let left = composition.cells.iter().map(|cell| cell.x).min().unwrap_or(0);
    for cell in &composition.cells {
        let row = usize::from(cell.y - top);
        rows.resize(rows.len().max(row + 1), String::new());
        let column = usize::from(cell.x - left);
        let shown = rows[row].chars().count();
        rows[row].extend(std::iter::repeat_n(' ', column.saturating_sub(shown)));
        rows[row].push_str(&cell.symbol);
    }
    rows
}

#[rstest]
fn boxed_command_wraps_between_graphemes(#[values(30, 50, 80)] width: u16) {
    let screen = Rect::new(0, 0, width, 24);
    let inner = usize::from(box_inner(column_width(width)));
    let command = "docker run --rm -it \
                   ghcr.io/example/a-very-long-image-name-that-cannot-fit:latest \
                   --env-file=/srv/app/config/production.environment make release";
    let rows = boxed_rows(command, Wrap::Graphemes, screen);
    let (last, full) = rows.split_last().expect("the command has rows");
    assert!(!full.is_empty(), "the command wraps: {rows:#?}");
    for row in full {
        assert_eq!(row.chars().count(), inner, "{row:?} fills the row: {rows:#?}");
    }
    assert!(last.chars().count() <= inner, "{rows:#?}");
    assert_eq!(rows.concat(), command);
}

#[rstest]
fn prose_box_still_wraps_between_words(screen: Rect) {
    let inner = usize::from(box_inner(column_width(screen.width)));
    let words = "word ".repeat(40);
    let rows = boxed_rows(words.trim_end(), Wrap::Words, screen);
    assert!(rows.len() > 1, "{rows:#?}");
    for row in &rows {
        assert!(row.starts_with("word"), "{row:?} starts at a word: {rows:#?}");
        assert!(row.ends_with("word"), "{row:?} ends at a word: {rows:#?}");
        assert!(row.chars().count() <= inner, "{rows:#?}");
    }
}

#[rstest]
fn composition_is_deterministic(screen: Rect) {
    assert_eq!(compose(&guess(), &[0], screen), compose(&guess(), &[0], screen));
    // The jitter varies the time between graphemes.
    let composition = compose(&[line("abcdefghij")], &[], screen);
    let gaps: Vec<Duration> =
        composition.cells.windows(2).map(|p| between(p[0].at, p[1].at)).collect();
    assert!(gaps.iter().any(|gap| *gap != gaps[0]), "{gaps:?}");
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    Line,
    Heading,
    Subtitle,
    Boxed,
    BoxedCommand,
    Reveal,
    Columns,
    Quote,
    Blank,
    HeadingArt,
    LogoImage,
    Logotype,
}

fn step(kind: Kind, text: &str) -> Step {
    let prose = prose!("{t}", t = text);
    match kind {
        Kind::Line => Step::Line(prose),
        Kind::Heading => Step::Heading(prose),
        Kind::Subtitle => Step::Subtitle(prose),
        Kind::Boxed => Step::Boxed {
            prose,
            wrap: Wrap::Words,
        },
        Kind::BoxedCommand => Step::Boxed {
            prose,
            wrap: Wrap::Graphemes,
        },
        Kind::Reveal => Step::Reveal {
            lead: None,
            prose,
            flood: None,
        },
        Kind::Columns => {
            let item = ListItem {
                label: prose.clone(),
                entry: prose.clone(),
            };
            Step::Columns(Columns {
                lists: vec![
                    ListColumn {
                        title: prose.clone(),
                        items: vec![item; 3],
                    },
                    ListColumn {
                        title: prose,
                        items: vec![],
                    },
                ],
                cues: vec![
                    Cue::Type(ListPart::Title { list: 1 }),
                    Cue::Show(ListPart::Label(ItemId { list: 0, item: 2 })),
                    Cue::Pause(BEAT_SHORT),
                    Cue::Type(ListPart::Entry(ItemId { list: 0, item: 0 })),
                    Cue::Show(ListPart::Entry(ItemId { list: 0, item: 1 })),
                    Cue::Type(ListPart::Entry(ItemId { list: 1, item: 0 })),
                ],
            })
        }
        Kind::Quote => Step::Quote(Quotation {
            words: prose.clone(),
            attribution: prose,
            accent: PINK.background,
        }),
        Kind::Blank => Step::Blank,
        Kind::HeadingArt => Step::Art(Art::Heading),
        Kind::LogoImage => Step::Art(Art::Logo(LogoForm::IMAGE)),
        Kind::Logotype => Step::Art(Art::Logo(LogoForm::Text)),
    }
}

fn any_kind() -> impl Strategy<Value = Kind> {
    prop_oneof![
        Just(Kind::Line),
        Just(Kind::Heading),
        Just(Kind::Subtitle),
        Just(Kind::Boxed),
        Just(Kind::BoxedCommand),
        Just(Kind::Reveal),
        Just(Kind::Columns),
        Just(Kind::Quote),
        Just(Kind::Blank),
        Just(Kind::HeadingArt),
        Just(Kind::LogoImage),
        Just(Kind::Logotype),
    ]
}

proptest! {
    /// A step that an option shows takes up the rows that the screen reserved for it, so
    /// answering moves nothing that was on the screen before the choice.
    #[test]
    fn measuring_agrees_with_placing(
        text in "[a-z ,.🐢世é\u{301}\n]{0,120}",
        kind in any_kind(),
        answer in 0..2usize,
        width in prop::sample::select(vec![40u16, 50, 80, 120]),
    ) {
        let steps = [
            line("question"),
            Step::Choice(Choice {
                options: vec![
                    option("a", vec![step(kind, &text), line("end")]),
                    option("b", vec![step(kind, &text), step(kind, &text)]),
                ],
            }),
        ];
        let area = Rect::new(0, 0, width, 60);
        let unanswered = compose(&steps, &[], area);
        let answered = compose(&steps, &[answer], area);
        prop_assert_eq!(
            positions(spelled(&unanswered, "question")),
            positions(spelled(&answered, "question"))
        );
    }

    /// Any text in any area lays out inside the area, keeps each wide grapheme whole, and
    /// appears in the order of the cells.
    #[test]
    fn cells_stay_inside_the_area(
        text in "[a-z ,.:🐢世é\u{301}\n\t\u{1b}]{0,300}",
        kind in any_kind(),
        x in 0..5u16,
        y in 0..5u16,
        width in 0..120u16,
        height in 0..40u16,
    ) {
        let area = Rect::new(x, y, width, height);
        let composition = compose(&[step(kind, &text), step(kind, &text)], &[], area);
        for cell in &composition.cells {
            prop_assert!(area.contains(Position::new(cell.x, cell.y)), "{cell:?} {area:?}");
            prop_assert!(!cell.symbol.chars().any(char::is_control), "{cell:?}");
        }
        for frame in &composition.frames {
            prop_assert_eq!(frame.rect.intersection(area), frame.rect);
        }
        if let Some(logo) = composition.logo {
            prop_assert!(!logo.rect.is_empty());
            prop_assert_eq!(logo.rect.intersection(area), logo.rect);
        }
        if let Some(logotype) = composition.logotype {
            prop_assert!(!logotype.rect.is_empty());
            prop_assert_eq!(logotype.rect.intersection(area), logotype.rect);
        }
        for pair in composition.cells.windows(2) {
            prop_assert!(pair[0].at <= pair[1].at, "{pair:?}");
            if pair[1].symbol.is_empty() {
                prop_assert_eq!(pair[1].y, pair[0].y);
                prop_assert_eq!(pair[1].x, pair[0].x + 1);
            }
        }
        if let Some(first) = composition.cells.first() {
            prop_assert!(!first.symbol.is_empty());
        }
    }
}
