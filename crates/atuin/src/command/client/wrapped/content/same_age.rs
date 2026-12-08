//! Things from computing history to compare a terminal age with.

/// Something from computing history and the year that it appeared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SameAge {
    pub year: i16,
    /// The thing, phrased to read after "That's the same age as".
    pub thing: &'static str,
}

/// Things from computing history, ordered by year.
pub const SAME_AGE: &[SameAge] = &[
    same(1928, "the 80-column punched card"),
    same(1930, "the Teletype Model 15"),
    same(1931, "Gödel's incompleteness theorems"),
    same(1936, "the Turing machine paper"),
    same(1937, "the Model K, a relay adder built on a kitchen table"),
    same(1938, "Konrad Zuse's Z1"),
    same(1939, "Hewlett-Packard"),
    same(1941, "Konrad Zuse's Z3"),
    same(1944, "the Harvard Mark I"),
    same(1945, "the von Neumann architecture"),
    same(1946, "ENIAC"),
    same(1947, "the transistor"),
    same(1947, "the first computer bug, an actual moth"),
    same(1948, "the Manchester Baby, the first stored-program computer"),
    same(1948, "information theory"),
    same(1949, "EDSAC"),
    same(1950, "the Turing test"),
    same(1951, "UNIVAC I"),
    same(1952, "the first compiler, Grace Hopper's A-0"),
    same(1956, "the hard disk drive"),
    same(1956, "the Dartmouth workshop that launched AI"),
    same(1957, "FORTRAN"),
    same(1958, "LISP"),
    same(1958, "the integrated circuit"),
    same(1959, "COBOL"),
    same(1960, "ALGOL 60"),
    same(1961, "MIT's CTSS time-sharing system"),
    same(1962, "Spacewar!, one of the first video games"),
    same(1963, "ASCII"),
    same(1963, "Sketchpad"),
    same(1964, "BASIC"),
    same(1964, "the IBM System/360"),
    same(1965, "Moore's law"),
    same(1966, "ELIZA, the first chatbot"),
    same(1967, "the Logo programming language"),
    same(1968, "the first computer mouse demo"),
    same(1968, "Dijkstra's letter against goto"),
    same(1969, "Unix"),
    same(1969, "the ARPANET"),
    same(1969, "RFC 1"),
    same(1970, "Pascal"),
    same(1970, "the relational database model"),
    same(1971, "ed, the standard text editor"),
    same(1971, "the Intel 4004"),
    same(1971, "the first network email"),
    same(1972, "the C programming language"),
    same(1972, "Pong"),
    same(1973, "grep"),
    same(1973, "Ethernet"),
    same(1974, "sed"),
    same(1974, "the Intel 8080"),
    same(1975, "Microsoft"),
    same(1975, "the Altair 8800"),
    same(1976, "Emacs"),
    same(1976, "vi"),
    same(1976, "Apple"),
    same(1977, "awk"),
    same(1977, "the Apple II"),
    same(1978, "the VT100"),
    same(1978, "the first spam email"),
    same(1979, "VisiCalc"),
    same(1979, "the Bourne shell"),
    same(1980, "Rogue"),
    same(1980, "Pac-Man"),
    same(1980, "Usenet"),
    same(1981, "the IBM PC"),
    same(1981, "MS-DOS"),
    same(1982, "the first :-) smiley"),
    same(1982, "the Commodore 64"),
    same(1983, "GNU"),
    same(1983, "WarGames"),
    same(1984, "the Macintosh"),
    same(1984, "the X Window System"),
    same(1984, "Tetris"),
    same(1985, "Windows 1.0"),
    same(1985, "the Free Software Foundation"),
    same(1986, "Brain, the first PC virus"),
    same(1987, "Perl"),
    same(1987, "GCC"),
    same(1988, "the Morris worm"),
    same(1988, "IRC"),
    same(1989, "Bash"),
    same(1989, "the World Wide Web proposal"),
    same(1990, "Zsh"),
    same(1990, "the first web browser"),
    same(1991, "Linux"),
    same(1991, "Vim"),
    same(1991, "Python"),
    same(1992, "the first text message"),
    same(1993, "Doom"),
    same(1993, "Debian"),
    same(1994, "Amazon"),
    same(1994, "the PlayStation"),
    same(1995, "SSH"),
    same(1995, "JavaScript"),
    same(1996, "Pokémon Red and Green"),
    same(1997, "Deep Blue's win over Kasparov"),
    same(1998, "Google"),
    same(1998, "the Open Source Initiative"),
    same(1999, "The Matrix"),
    same(2000, "the PlayStation 2"),
    same(2001, "Wikipedia"),
    same(2001, "the iPod"),
    same(2003, "WordPress"),
    same(2004, "Gmail"),
    same(2004, "Ubuntu"),
    same(2005, "Git"),
    same(2005, "YouTube"),
    same(2006, "Twitter"),
    same(2007, "the iPhone"),
    same(2008, "GitHub"),
    same(2008, "Stack Overflow"),
    same(2009, "the Go programming language"),
    same(2009, "Minecraft"),
    same(2010, "the iPad"),
    same(2011, "Watson's Jeopardy! win"),
    same(2012, "the Raspberry Pi"),
    same(2013, "Docker"),
    same(2014, "Swift"),
    same(2015, "Rust 1.0"),
    same(2016, "AlphaGo's win over Lee Sedol"),
];

const fn same(year: i16, thing: &'static str) -> SameAge {
    SameAge { year, thing }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use rstest::rstest;

    use super::*;
    use crate::command::client::wrapped::content::tool_years::TOOL_YEARS;

    #[rstest]
    fn same_age_is_ordered_by_year() {
        assert!(SAME_AGE.is_sorted_by_key(|entry| entry.year));
    }

    #[rstest]
    fn same_age_has_about_100_things() {
        assert!((90..=130).contains(&SAME_AGE.len()), "{}", SAME_AGE.len());
    }

    #[rstest]
    fn same_age_things_are_unique() {
        let mut seen = HashSet::new();
        for entry in SAME_AGE {
            assert!(seen.insert(entry.thing), "{entry:?}");
        }
    }

    #[rstest]
    fn same_age_things_are_single_lines() {
        for entry in SAME_AGE {
            assert!(!entry.thing.is_empty() && !entry.thing.contains('\n'), "{entry:?}");
            assert_eq!(entry.thing, entry.thing.trim(), "{entry:?}");
        }
    }

    #[rstest]
    #[case::ed("ed, the standard text editor", "ed")]
    #[case::grep("grep", "grep")]
    #[case::sed("sed", "sed")]
    #[case::emacs("Emacs", "emacs")]
    #[case::vi("vi", "vi")]
    #[case::awk("awk", "awk")]
    #[case::bourne_shell("the Bourne shell", "sh")]
    #[case::perl("Perl", "perl")]
    #[case::gcc("GCC", "gcc")]
    #[case::bash("Bash", "bash")]
    #[case::zsh("Zsh", "zsh")]
    #[case::python("Python", "python")]
    #[case::vim("Vim", "vim")]
    #[case::ssh("SSH", "ssh")]
    #[case::git("Git", "git")]
    #[case::go("the Go programming language", "go")]
    #[case::docker("Docker", "docker")]
    #[case::swift("Swift", "swift")]
    fn shared_items_agree_on_their_year(#[case] thing: &str, #[case] tool: &str) {
        let thing_year = SAME_AGE.iter().find(|entry| entry.thing == thing).map(|entry| entry.year);
        let tool_year = TOOL_YEARS.iter().find(|entry| entry.tool == tool).map(|entry| entry.year);

        assert!(thing_year.is_some(), "{thing} is listed");
        assert_eq!(thing_year, tool_year, "{thing} and {tool}");
    }
}
