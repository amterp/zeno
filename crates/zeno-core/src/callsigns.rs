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

/// A word `taken` says no live pane is called, chosen with the machine's entropy, and one
/// `unwelcome` says nothing against while any such word is free.
pub fn draw(taken: impl Fn(&str) -> bool, unwelcome: impl Fn(&str) -> bool) -> String {
    let mut roll = [0u8; 8];
    if OsRandom.fill_bytes(&mut roll).is_err() {
        // Never on a platform Zeno runs on; a name is not something to go without over it.
        roll = monotonic_now().to_le_bytes();
    }
    draw_from(taken, unwelcome, u64::from_le_bytes(roll))
}

/// [`draw`], chosen by `roll`, so that a test can say which.
///
/// Uniform over the free words rather than the first free one after a random start, which would
/// favour whichever word follows a run of taken ones. When every word is taken, as it is with
/// as many panes open as there are words, the words come round again with a number: `otter-2`.
pub fn draw_from(
    taken: impl Fn(&str) -> bool,
    unwelcome: impl Fn(&str) -> bool,
    roll: u64,
) -> String {
    for round in 1usize.. {
        let free: Vec<String> = CALLSIGNS
            .iter()
            .map(|word| if round == 1 { (*word).to_string() } else { format!("{word}-{round}") })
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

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
        const NOT: &[&str] = &[
            "idle", "stuck", "done", "gone", "blocked", "working", "waiting", "human", "agent",
            "pane", "tab", "window", "shell", "zeno", "daemon", "claude", "codex", "echo", "rust",
            "ruby",
        ];
        for word in NOT {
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
        for roll in 0..CALLSIGNS.len() as u64 {
            let word = draw_from(|word| held.contains(&word), |_| false, roll);
            assert!(!held.contains(&word.as_str()));
            assert!(CALLSIGNS.contains(&word.as_str()));
        }
    }

    #[test]
    fn once_every_word_is_held_they_come_round_again_numbered() {
        let word = draw_from(|word| !word.ends_with("-2"), |_| false, 0);
        assert_eq!(word, format!("{}-2", CALLSIGNS[0]));
        let word = draw_from(|word| !word.ends_with("-3"), |_| false, 7);
        assert_eq!(word, format!("{}-3", CALLSIGNS[7]));
    }

    #[test]
    fn the_machines_entropy_draws_a_word() {
        assert!(CALLSIGNS.contains(&draw(|_| false, |_| false).as_str()));
    }

    #[test]
    fn an_unwelcome_word_is_drawn_only_once_no_other_is_free() {
        let (otter, maple) = (CALLSIGNS[0], CALLSIGNS[1]);
        for roll in 0..CALLSIGNS.len() as u64 {
            let word = draw_from(|_| false, |word| word == otter, roll);
            assert_ne!(word, otter, "drawn though others were free");
        }
        let only_two = |word: &str| word != otter && word != maple;
        for roll in 0..4 {
            assert_eq!(draw_from(only_two, |word| word == otter, roll), maple);
        }
        assert_eq!(draw_from(|word| word != otter, |_| true, 3), otter, "never left without one");
    }
}
