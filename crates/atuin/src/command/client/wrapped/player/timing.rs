//! The timing and layout values of the player, kept together so that check-ins can tune them.

use std::time::Duration;

/// The time to type one grapheme.
pub const CHAR: Duration = Duration::from_millis(30);
/// The extra time after a comma that a space or the end of the text follows.
pub const COMMA_PAUSE: Duration = Duration::from_millis(100);
/// The extra time after `.`, `!`, `?` or `:` that a space or the end of the text follows.
pub const STOP_PAUSE: Duration = Duration::from_millis(230);
/// The pause for a `|` beat.
pub const BEAT_SHORT: Duration = Duration::from_millis(400);
/// The pause between the ranks of a countdown and its first entry.
pub const COUNTDOWN_WAIT: Duration = Duration::from_millis(700);
/// The pause for a `||` beat.
pub const BEAT_LONG: Duration = Duration::from_millis(930);
/// The time from a box's frame appearing to its text starting to type.
pub const FRAME_DRAW: Duration = Duration::from_millis(170);
/// The time that a reveal takes to land.
pub const LAND: Duration = Duration::from_millis(600);
/// The time that the block letters of the heading take to land.
pub const ART_LAND: Duration = Duration::from_millis(1200);
/// The time that a reveal's flood takes to sweep across the screen, and that the flood of an
/// engulf takes to grow over the screen.
pub const FLOOD: Duration = Duration::from_millis(700);
/// The depth in columns of the band behind the front of a flood that engulfs a screen, over which
/// the screen's text fades into the flood.
pub const ENGULF_FADE: u16 = 16;
/// The time between two list items appearing.
pub const LIST_ITEM: Duration = Duration::from_millis(230);
/// The time that a screen takes to dissolve before the next screen of the same scene starts.
pub const LEAVE: Duration = Duration::from_millis(450);
/// The time that the last screen of a scene takes to sweep out to the stage.
pub const SCENE_LEAVE: Duration = Duration::from_millis(800);
/// The width in columns of the soft edge of the sweep between scenes.
pub const SCENE_SWEEP_EDGE: u16 = 16;
/// The time that the empty stage holds between two scenes.
pub const SCENE_GAP: Duration = Duration::from_millis(400);
/// The time that the last screen of the film takes to dissolve before the summary card.
pub const FINALE_LEAVE: Duration = Duration::from_millis(1500);
/// The time that the empty stage holds between the last screen and the summary card.
pub const FINALE_GAP: Duration = Duration::from_millis(1000);
/// The time that a scene that advances by itself stays once it has played.
pub const AUTO_ADVANCE: Duration = Duration::from_millis(1670);
/// How far the time to type one grapheme can stray from `CHAR`, as a fraction of `CHAR`.
pub const JITTER: f64 = 0.3;

/// The time between two entries of a ticker. Each new entry appears on the bottom row, and the
/// rows above it move up.
pub const TICKER_STEP: Duration = Duration::from_millis(600);
/// The time that a new entry of a ticker takes to fade in, and that the entry on the top row
/// takes to fade out before it leaves.
///
/// The fade is at most a third of `TICKER_STEP`, so that the ticker rests between two steps, with
/// every entry in its full colors.
pub const TICKER_FADE: Duration = Duration::from_millis(200);

/// The widest that the text column gets.
pub const COLUMN_MAX_WIDTH: u16 = 72;
/// The columns that the text column leaves free, across both sides of the screen.
pub const COLUMN_MARGIN: u16 = 8;
/// The blank columns after each letter of a heading.
pub const HEADING_SPACING: u16 = 1;
/// The blank columns between a box's frame and its text, on each side.
pub const BOX_PADDING: u16 = 1;
/// The blank columns between two lists that are side by side.
pub const LIST_GAP: u16 = 4;
/// The blank columns between a choice option's label and the edge of the option, on each side.
pub const OPTION_PADDING: u16 = 1;
/// The blank columns between two choice options.
pub const OPTION_GAP: u16 = 2;
/// The blank columns that block letters and the logo keep free on each side of the screen. A
/// screen too narrow for the block letters shows their text in plain letters.
pub const ART_MARGIN: u16 = 2;
/// The longest wait for the terminal to answer which image protocol it supports, before the
/// film shows the logo in block characters.
pub const IMAGE_QUERY_TIMEOUT: Duration = Duration::from_millis(500);
/// The longest wait for tmux to list the features of its client, before the film uses 256 colors.
pub const TMUX_QUERY_TIMEOUT: Duration = Duration::from_millis(300);
/// The rows that the logo image takes up at most on a screen `MIN_HEIGHT` rows tall. A taller
/// screen gives the logo more rows in proportion to its height. The image is never wider than the
/// heading, so a wide image takes up fewer rows.
pub const LOGO_ROWS: u16 = 5;
/// The time that a notice shows in place of the prompt. For example, the notice that says that the
/// final card was copied shows for this long.
pub const NOTICE: Duration = Duration::from_millis(1500);
/// The time that the prompt takes to fade in.
pub const PROMPT_FADE: Duration = Duration::from_millis(600);
/// The time after a key during which the same key, if it's enter or a number key, doesn't answer a
/// choice, so that the repeats of a held key can't answer one.
pub const CHOICE_DEBOUNCE: Duration = Duration::from_millis(150);
/// The time after a key brings up a choice during which the same key, if it's enter or a number
/// key, doesn't answer the choice. The time outlasts common OS key-repeat delays, so that the
/// first repeat of a held key can't answer the choice that the key brought up.
pub const CHOICE_ARM: Duration = Duration::from_millis(700);
/// The time that the highlight on the prompt takes to sweep across the line.
pub const SHINE_SWEEP: Duration = Duration::from_millis(1400);
/// The time that the prompt rests without the highlight after each sweep.
pub const SHINE_REST: Duration = Duration::from_millis(2200);
/// The width in columns of the highlight on the prompt.
pub const SHINE_BAND: u16 = 4;
/// The shortest pause in the typing during which the cursor blinks.
pub const BLINK_MIN_PAUSE: Duration = BEAT_LONG;
/// The time that a blinking cursor stays shown, and then stays hidden.
pub const CURSOR_BLINK: Duration = Duration::from_millis(530);
/// The time after which the colors of the heading repeat.
///
/// The shimmer mirrors the heading's gradient, so that the gradient runs across the heading and
/// back across a second heading off the screen. Both headings' worth of colors scroll through the
/// heading in this time, which moves the colors by one heading every 3 s.
pub const SHIMMER_PERIOD: Duration = Duration::from_millis(6000);

/// The narrowest terminal that the film plays in.
pub const MIN_WIDTH: u16 = 80;
/// The shortest terminal that the film plays in.
pub const MIN_HEIGHT: u16 = 24;
/// The time between frames when text is typing or an effect is running.
pub const FRAME_FAST: Duration = Duration::from_millis(16);
/// The time between frames when the film is too small to show, or nothing on it is moving.
pub const FRAME_SLOW: Duration = Duration::from_millis(50);
/// The most time that one frame advances the film by, so that a stopped or stalled process pauses
/// the film instead of skipping it ahead.
pub const MAX_FRAME_STEP: Duration = Duration::from_millis(100);

/// The time that "Get ready to type!" shows before the countdown of the typing game.
pub const GAME_GET_READY: Duration = Duration::from_millis(1200);
/// The time that the time bar of the typing game takes to fill up as "Get ready to type!" shows.
pub const GAME_BAR_FILL: Duration = Duration::from_millis(900);
/// The number that the countdown of the typing game starts from.
pub const GAME_COUNT_FROM: u8 = 3;
const _: () = assert!(GAME_COUNT_FROM < 10, "the countdown shows as one digit of block art");
/// The time that each number of the countdown shows.
pub const GAME_COUNT: Duration = Duration::from_millis(700);
/// The time that a number of the countdown, or "GO!", takes to land.
pub const GAME_COUNT_LAND: Duration = Duration::from_millis(250);
/// The time that "GO!" shows. The viewer can already type during it, and the time is running.
pub const GAME_GO: Duration = Duration::from_millis(500);
/// The time that a fast typist takes to type a grapheme, which is eight graphemes a second.
pub const GAME_TYPIST_GRAPHEME: Duration = Duration::from_millis(125);
/// The fraction of a fast typist's time that the viewer gets to type the command.
pub const GAME_TIME_CUT: f64 = 0.35;
/// The least time that the viewer gets to type the command.
pub const GAME_MIN_TIME: Duration = Duration::from_secs(3);
/// The most time that the viewer gets to type the command.
pub const GAME_MAX_TIME: Duration = Duration::from_secs(8);
/// The time that "OUT OF TIME", or the line for a viewer who typed the command, shows before the
/// game is over.
pub const GAME_ENDING: Duration = Duration::from_millis(1000);
/// The time that the scene of the typing game holds once the game is over, before it advances.
pub const GAME_AFTER: Duration = Duration::from_millis(1000);
/// The fraction of the time that is left when the time bar turns from green to yellow.
pub const GAME_WARN_LEFT: f64 = 0.5;
/// The fraction of the time that is left when the time bar turns from yellow to red.
pub const GAME_ALARM_LEFT: f64 = 0.2;
/// The rows that the time bar takes up.
pub const GAME_BAR_HEIGHT: u16 = 3;
