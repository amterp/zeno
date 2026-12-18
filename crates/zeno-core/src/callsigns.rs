//! The words a pane is called by until somebody names it (`otter`, `maple`, `cobalt`).
//!
//! A pane's id (`p29te12q4t`) is its permanent address, and nobody can remember one, so every
//! pane is also drawn one of these: a word a person can read off a row and type after `--pane`,
//! and an agent can say. One word rather than an adjective and a noun, because a name only has
//! to tell apart the panes that are open at once, and a few hundred words do that at half the
//! length. Not `claude-3`, which is wrong once the pane runs something else.
//!
//! **No two words share their first three letters**, so three keystrokes say which word you
//! mean, and a completer has nothing to choose between after them. Plain lowercase nouns of
//! four to seven letters: nothing that reads as an agent's state (`idle`, `stuck`), as one of
//! Zeno's own nouns (`pane`, `tab`, `shell`), as a harness or a language, or badly when it is
//! the subject of "is stuck" or "needs you", nor anything speech-to-text mishears or that names
//! an AI model or a common UI or programming noun. The tests below hold the list to the rules
//! code can check.
//!
//! A person can drop built-in words and add their own (`[callsigns]` in `config.toml`), which
//! [`pool`] turns into the words a daemon draws from. An added word is held only to the shape
//! of a callsign and kept off Zeno's own vocabulary ([`RESERVED`]), not to the prefix rule: it is
//! somebody's chosen name, and refusing `otterly` because `otter` is built in would be wrong.
//!
//! The daemon draws, because it knows which words its live panes hold and is the one that has
//! to name a pane no window asked for. It also knows what would make a word a poor choice: one
//! that appears in the pane's directory or in what its other panes are called, so that `swan`
//! is not drawn inside a project called swan, and one a pane closed with moments ago, so that
//! a name in a message still means the pane it meant. Those are preferences rather than rules,
//! because a word is never something to go without.

use flexid::{OsRandom, RandomSource};

use crate::diagnostics::monotonic_now;

/// Every word a pane can be drawn.
pub const CALLSIGNS: &[&str] = &[
    "acorn", "adder", "algae", "almond", "amber", "anchor", "anvil", "apricot", "aspen", "aster",
    "attic", "baboon", "bacon", "badger", "bagel", "bamboo", "banjo", "barley", "basil", "beaver",
    "beetle", "birch", "bison", "blaze", "blimp", "blossom", "bluff", "bobcat", "bonsai", "bottle",
    "boulder", "bramble", "breeze", "brook", "buckle", "buffalo", "bunny", "buzzard", "cabin",
    "cactus", "cairn", "canyon", "carrot", "castle", "cavern", "cedar", "cello", "chalk", "chimp",
    "chowder", "cider", "cinder", "cliff", "clover", "coast", "cobalt", "colt", "condor", "copper",
    "coral", "cotton", "cougar", "cove", "cowboy", "crane", "crest", "cricket", "crocus", "cuckoo",
    "cupcake", "daisy", "dancer", "denim", "diamond", "dingo", "dodo", "dolphin", "domino",
    "donkey", "dragon", "drum", "dune", "dusk", "eagle", "eclipse", "egret", "elbow", "elder",
    "ember", "ermine", "falcon", "fawn", "feather", "fennel", "ferret", "fiddle", "finch", "fjord",
    "flan", "flint", "flute", "forest", "fossil", "frost", "fudge", "galaxy", "gannet", "garnet",
    "gazelle", "gecko", "geode", "gerbil", "geyser", "giant", "gibbon", "ginger", "giraffe",
    "glacier", "glider", "globe", "goat", "goblet", "gold", "gong", "goose", "gopher", "gourd",
    "grape", "guava", "guitar", "gull", "gumbo", "guppy", "gust", "hammock", "harbor", "hawk",
    "hazel", "hedge", "helmet", "heron", "hickory", "hill", "hippo", "holly", "honey", "hornet",
    "hound", "husky", "ibex", "ibis", "iceberg", "igloo", "indigo", "ingot", "iris", "iron",
    "island", "ivory", "jackal", "jade", "jaguar", "jasmine", "jelly", "jerky", "jester", "jigsaw",
    "journey", "juniper", "kale", "kayak", "kazoo", "kelp", "kettle", "kimchi", "kiosk", "kite",
    "kiwi", "koala", "kraken", "krill", "lagoon", "lake", "lamb", "lantern", "lapis", "lark",
    "lasso", "laurel", "lava", "ledge", "lemon", "lentil", "leopard", "lily", "lime", "linen",
    "lion", "lizard", "lobster", "locket", "lodge", "lotus", "magpie", "mammoth", "mango", "maple",
    "marble", "meadow", "meerkat", "melon", "merlin", "mesa", "meteor", "mint", "mitten", "mochi",
    "mole", "monsoon", "moose", "moss", "moth", "mound", "muffin", "nacho", "napkin", "narwhal",
    "nebula", "nectar", "needle", "nest", "nettle", "newt", "nickel", "nimbus", "nomad", "noodle",
    "nutmeg", "oasis", "oatmeal", "ocean", "okra", "olive", "onion", "onyx", "opal", "orbit",
    "orchid", "organ", "oriole", "osprey", "ostrich", "otter", "oyster", "paddle", "palace",
    "papaya", "parrot", "pastry", "peach", "pebble", "pecan", "pelican", "penguin", "pepper",
    "perch", "pesto", "pigeon", "pike", "pine", "pirate", "pixie", "plover", "plum", "pocket",
    "pollen", "pony", "poodle", "poppy", "possum", "prairie", "pretzel", "prism", "puffin",
    "pulsar", "pumpkin", "puzzle", "quartz", "quill", "quokka", "rabbit", "radish", "rainbow",
    "ramen", "ranger", "rapids", "rattle", "raven", "redwood", "reef", "rhino", "ribbon", "ridge",
    "ripple", "river", "robin", "rocket", "rook", "rover", "rudder", "saddle", "saffron", "sage",
    "sailor", "salmon", "sandal", "sapling", "satin", "scarab", "seal", "shadow", "shield",
    "shore", "shrew", "sickle", "sierra", "silver", "skate", "skunk", "skylark", "slate", "sleet",
    "sloth", "snail", "snipe", "sorrel", "sparrow", "spear", "spire", "sponge", "spruce", "squid",
    "statue", "stone", "summit", "sunset", "sushi", "swan", "sword", "taco", "taffy", "tango",
    "tapir", "tassel", "tavern", "teal", "temple", "thistle", "thorn", "thunder", "tiger",
    "timber", "tofu", "topaz", "tram", "trifle", "trout", "tuba", "tulip", "tundra", "turtle",
    "typhoon", "unicorn", "urchin", "valley", "velvet", "viking", "villa", "vine", "violet",
    "vixen", "vortex", "voyage", "waffle", "walrus", "wasp", "water", "weasel", "whale", "willow",
    "wolf", "wombat", "yarrow", "yeti", "yodel", "yucca", "zebra", "zephyr", "zest", "zipper",
];

/// Words a person may not add to the pool: an agent's state, which `otter is idle` would make
/// ambiguous, and Zeno's own nouns and participants, which a callsign would shadow in prose and
/// in a `--pane` argument.
pub const RESERVED: &[&str] = &[
    "idle",
    "stuck",
    "done",
    "gone",
    "blocked",
    "working",
    "waiting",
    "crashed",
    "unknown",
    "unreachable",
    "human",
    "agent",
    "pane",
    "tab",
    "window",
    "shell",
    "zeno",
    "daemon",
    "helper",
];

/// The shortest and longest word a person may add or exclude.
const LETTERS: std::ops::RangeInclusive<usize> = 3..=16;

/// What `[callsigns]` in `config.toml` says about the pool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallsignSettings {
    /// Words added to the built-in ones, in the order the file lists them, each once.
    pub add: Vec<String>,
    /// Built-in words never to draw, each once. A word that is not built in is ignored, so a file
    /// keeps working when an upgrade drops a word it excluded.
    pub exclude: Vec<String>,
}

impl CallsignSettings {
    /// The settings with `add` and `exclude` checked and each word kept once, or why not. Refused
    /// when a word is not a callsign's shape, an added word is [`RESERVED`] or shaped like a pane
    /// id, a word is both added and excluded, or nothing would be left to draw.
    pub fn new(add: Vec<String>, exclude: Vec<String>) -> Result<CallsignSettings, String> {
        let settings = CallsignSettings { add: once_each(add), exclude: once_each(exclude) };
        for word in &settings.add {
            check_shape(word, "add")?;
            if crate::names::is_spelled_as_minted(word, 'p') {
                return Err(format!(
                    "{word:?} in `add` has the shape of a pane id (`p` and nine more letters or \
                     digits), and an address naming a pane's id reaches that pane first"
                ));
            }
            if RESERVED.contains(&word.as_str()) {
                return Err(format!(
                    "{word:?} in `add` is one of Zeno's own words ({}), which a callsign would \
                     make ambiguous",
                    RESERVED.join(", ")
                ));
            }
        }
        for word in &settings.exclude {
            check_shape(word, "exclude")?;
            if settings.add.contains(word) {
                return Err(format!(
                    "{word:?} is in both `add` and `exclude`; keep it in the one you mean"
                ));
            }
        }
        if settings.pool().is_empty() {
            return Err("`exclude` takes out every built-in word and `add` adds none, which \
                        leaves no word to call a pane by"
                .to_string());
        }
        Ok(settings)
    }

    /// The words a pane can be drawn: the built-in ones less `exclude`, then `add`.
    pub fn pool(&self) -> Vec<String> {
        let built_in = CALLSIGNS
            .iter()
            .filter(|word| !self.exclude.iter().any(|excluded| excluded == *word))
            .map(|word| (*word).to_string());
        let added = self.add.iter().filter(|word| !CALLSIGNS.contains(&word.as_str())).cloned();
        built_in.chain(added).collect()
    }
}

fn once_each(words: Vec<String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::with_capacity(words.len());
    for word in words {
        if !kept.contains(&word) {
            kept.push(word);
        }
    }
    kept
}

/// Lowercase ASCII letters only, so that a word is never read as a pane id (`p29te12q4t`), an
/// address (`@human`, `otter@devenv`), a numbered repeat (`otter-2`) or a group (`a+b`).
fn check_shape(word: &str, list: &str) -> Result<(), String> {
    if LETTERS.contains(&word.len()) && word.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return Ok(());
    }
    Err(format!(
        "{word:?} in `{list}` is not a callsign: one has {} to {} lowercase letters, a to z, and \
         nothing else",
        LETTERS.start(),
        LETTERS.end()
    ))
}

/// A word from `pool` that `taken` says no live pane is called, chosen with the machine's
/// entropy, and one `unwelcome` says nothing against while any such word is free.
pub fn draw(
    pool: &[String],
    taken: impl Fn(&str) -> bool,
    unwelcome: impl Fn(&str) -> bool,
) -> String {
    let mut roll = [0u8; 8];
    if OsRandom.fill_bytes(&mut roll).is_err() {
        // Never on a platform Zeno runs on; a name is not something to go without over it.
        roll = monotonic_now().to_le_bytes();
    }
    draw_from(pool, taken, unwelcome, u64::from_le_bytes(roll))
}

/// [`draw`], chosen by `roll`, so that a test can say which.
///
/// Uniform over the free words rather than the first free one after a random start, which would
/// favour whichever word follows a run of taken ones. When every word is taken, as it is with
/// as many panes open as there are words, the words come round again with a number: `otter-2`.
/// An empty `pool` draws from the built-in words, so that a pane is never left without a name.
pub fn draw_from(
    pool: &[String],
    taken: impl Fn(&str) -> bool,
    unwelcome: impl Fn(&str) -> bool,
    roll: u64,
) -> String {
    let built_in: Vec<String>;
    let pool = if pool.is_empty() {
        built_in = built_in_pool();
        &built_in
    } else {
        pool
    };
    for round in 1usize.. {
        let free: Vec<String> = pool
            .iter()
            .map(|word| if round == 1 { word.clone() } else { format!("{word}-{round}") })
            .filter(|word| !taken(word))
            .collect();
        let welcome: Vec<String> = free.iter().filter(|word| !unwelcome(word)).cloned().collect();
        let free = if welcome.is_empty() { free } else { welcome };
        if !free.is_empty() {
            let at = usize::try_from(roll % free.len() as u64).unwrap_or_default();
            return free.into_iter().nth(at).unwrap_or_default();
        }
    }
    unreachable!("a round past every number there is")
}

/// The built-in words, as a pool.
pub fn built_in_pool() -> Vec<String> {
    CALLSIGNS.iter().map(|word| (*word).to_string()).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|word| (*word).to_string()).collect()
    }

    #[test]
    fn there_are_four_hundred_plain_short_words() {
        assert_eq!(CALLSIGNS.len(), 400);
        for word in CALLSIGNS {
            assert!((4..=7).contains(&word.len()), "{word} is not four to seven letters");
            assert!(word.bytes().all(|byte| byte.is_ascii_lowercase()), "{word} is not plain");
        }
    }

    #[test]
    fn no_two_words_share_their_first_three_letters() {
        let mut seen = BTreeMap::new();
        for word in CALLSIGNS {
            if let Some(other) = seen.insert(&word[..3], word) {
                panic!("{other} and {word} both begin {}", &word[..3]);
            }
        }
    }

    #[test]
    fn no_word_reads_as_a_state_one_of_zenos_nouns_or_a_harness() {
        const HARNESSES_AND_LANGUAGES: &[&str] = &["claude", "codex", "echo", "rust", "ruby"];
        for word in RESERVED.iter().chain(HARNESSES_AND_LANGUAGES) {
            assert!(!CALLSIGNS.contains(word), "{word} is in the list");
        }
    }

    #[test]
    fn no_word_names_a_model_a_ui_noun_or_one_speech_to_text_mishears() {
        const PRUNED: &[&str] =
            &["sonnet", "llama", "tabby", "engine", "button", "field", "bell", "mirror", "wren"];
        for word in PRUNED {
            assert!(!CALLSIGNS.contains(word), "{word} is in the list");
        }
    }

    #[test]
    fn a_drawn_word_is_one_no_live_pane_holds() {
        let held = ["otter", "maple"];
        let pool = built_in_pool();
        for roll in 0..CALLSIGNS.len() as u64 {
            let word = draw_from(&pool, |word| held.contains(&word), |_| false, roll);
            assert!(!held.contains(&word.as_str()));
            assert!(CALLSIGNS.contains(&word.as_str()));
        }
    }

    #[test]
    fn once_every_word_is_held_they_come_round_again_numbered() {
        let pool = built_in_pool();
        let word = draw_from(&pool, |word| !word.ends_with("-2"), |_| false, 0);
        assert_eq!(word, format!("{}-2", CALLSIGNS[0]));
        let word = draw_from(&pool, |word| !word.ends_with("-3"), |_| false, 7);
        assert_eq!(word, format!("{}-3", CALLSIGNS[7]));
    }

    #[test]
    fn the_machines_entropy_draws_a_word() {
        let pool = words(&["milo"]);
        assert_eq!(draw(&pool, |_| false, |_| false), "milo");
        assert!(CALLSIGNS.contains(&draw(&[], |_| false, |_| false).as_str()));
    }

    #[test]
    fn an_unwelcome_word_is_drawn_only_once_no_other_is_free() {
        let pool = built_in_pool();
        let (otter, maple) = (CALLSIGNS[0], CALLSIGNS[1]);
        for roll in 0..CALLSIGNS.len() as u64 {
            let word = draw_from(&pool, |_| false, |word| word == otter, roll);
            assert_ne!(word, otter, "drawn though others were free");
        }
        let only_two = |word: &str| word != otter && word != maple;
        for roll in 0..4 {
            assert_eq!(draw_from(&pool, only_two, |word| word == otter, roll), maple);
        }
        let drawn = draw_from(&pool, |word| word != otter, |_| true, 3);
        assert_eq!(drawn, otter, "never left without one");
    }

    #[test]
    fn the_pool_is_the_built_in_words_less_those_excluded_and_then_those_added() {
        let settings =
            CallsignSettings::new(words(&["milo", "pixel"]), words(&["otter", "birch"])).unwrap();
        let pool = settings.pool();
        assert_eq!(pool.len(), CALLSIGNS.len());
        assert!(!pool.contains(&"otter".to_string()) && !pool.contains(&"birch".to_string()));
        assert_eq!(&pool[pool.len() - 2..], ["milo", "pixel"]);
        assert_eq!(CallsignSettings::default().pool(), built_in_pool());
    }

    #[test]
    fn an_added_word_may_share_its_first_three_letters_with_a_built_in_one() {
        assert!(CALLSIGNS.contains(&"otter"));
        let settings = CallsignSettings::new(words(&["otterly", "ott"]), Vec::new()).unwrap();
        assert!(settings.pool().ends_with(&words(&["otterly", "ott"])));
    }

    #[test]
    fn a_word_listed_twice_counts_once() {
        let settings =
            CallsignSettings::new(words(&["milo", "milo", "otter"]), words(&["birch", "birch"]))
                .unwrap();
        assert_eq!(settings.add, ["milo", "otter"]);
        assert_eq!(settings.exclude, ["birch"]);
        let pool = settings.pool();
        assert_eq!(pool.iter().filter(|word| *word == "otter").count(), 1, "built in already");
        assert_eq!(pool.len(), CALLSIGNS.len());
    }

    #[test]
    fn excluding_a_word_that_is_not_built_in_changes_nothing() {
        let settings = CallsignSettings::new(Vec::new(), words(&["wren", "nosuchword"])).unwrap();
        assert_eq!(settings.pool(), built_in_pool());
    }

    #[test]
    fn a_word_that_is_not_a_callsigns_shape_is_refused() {
        for bad in [
            "",
            "ab",
            "Milo",
            "milo ",
            " milo",
            "mi lo",
            "milo2",
            "p29te12q4t",
            "@human",
            "otter@devenv",
            "otter-2",
            "a+b",
            "café",
            "abcdefghijklmnopq",
        ] {
            let added = CallsignSettings::new(words(&[bad]), Vec::new()).unwrap_err();
            assert!(added.contains("in `add` is not a callsign"), "{bad:?}: {added}");
            let excluded = CallsignSettings::new(Vec::new(), words(&[bad])).unwrap_err();
            assert!(excluded.contains("in `exclude` is not a callsign"), "{bad:?}: {excluded}");
        }
        assert!(CallsignSettings::new(words(&["abc", "abcdefghijklmnop"]), Vec::new()).is_ok());
    }

    #[test]
    fn a_word_shaped_like_a_pane_id_cannot_be_added() {
        let refused = CallsignSettings::new(words(&["paaaaabcdf"]), Vec::new()).unwrap_err();
        assert!(refused.contains("shape of a pane id"), "{refused}");
        assert!(CallsignSettings::new(words(&["paaaaabcd", "taaaaabcdf"]), Vec::new()).is_ok());
    }

    #[test]
    fn zenos_own_words_cannot_be_added() {
        for reserved in ["idle", "human", "zeno", "pane", "tab", "helper"] {
            let refused = CallsignSettings::new(words(&[reserved]), Vec::new()).unwrap_err();
            assert!(refused.contains("one of Zeno's own words"), "{reserved}: {refused}");
        }
    }

    #[test]
    fn a_word_both_added_and_excluded_is_refused() {
        let refused = CallsignSettings::new(words(&["milo"]), words(&["milo"])).unwrap_err();
        assert!(refused.contains("in both `add` and `exclude`"), "{refused}");
        let refused = CallsignSettings::new(words(&["otter"]), words(&["otter"])).unwrap_err();
        assert!(refused.contains("in both `add` and `exclude`"), "{refused}");
    }

    #[test]
    fn excluding_every_word_is_refused_unless_some_are_added() {
        let refused = CallsignSettings::new(Vec::new(), built_in_pool()).unwrap_err();
        assert!(refused.contains("leaves no word"), "{refused}");
        let settings = CallsignSettings::new(words(&["milo"]), built_in_pool()).unwrap();
        assert_eq!(settings.pool(), ["milo"]);
    }
}
