use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::words::{GuardWord, Verb};

/// What a caller expects of one field: a value it saw, or that the field is absent, which Lua
/// writes as `false`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Want<T> {
    Absent,
    Is(T),
}

impl<T: PartialEq> Want<T> {
    fn holds(&self, now: Option<&T>) -> bool {
        match (self, now) {
            (Want::Absent, None) => true,
            (Want::Is(wanted), Some(now)) => wanted == now,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Episode {
    Turn,
    Work,
    Rest,
    Block,
    Wait,
    UnreadInput,
    Orphan,
}

impl Episode {
    pub const ALL: [Episode; 7] = [
        Episode::Turn,
        Episode::Work,
        Episode::Rest,
        Episode::Block,
        Episode::Wait,
        Episode::UnreadInput,
        Episode::Orphan,
    ];

    pub fn word(self) -> GuardWord {
        match self {
            Episode::Turn => GuardWord::Turn,
            Episode::Work => GuardWord::Work,
            Episode::Rest => GuardWord::Rest,
            Episode::Block => GuardWord::Block,
            Episode::Wait => GuardWord::Wait,
            Episode::UnreadInput => GuardWord::UnreadInput,
            Episode::Orphan => GuardWord::Orphan,
        }
    }

    pub fn parse(word: &str) -> Option<Episode> {
        Episode::ALL.into_iter().find(|episode| episode.word().as_str() == word)
    }
}

/// One field of an episode, as a guard compares it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scalar {
    Bool(bool),
    Int(i64),
    Text(String),
}

/// What a caller expects of an episode: that the pane is in none, the episode's number, or every
/// field of a table the caller read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpisodeWant {
    Absent,
    Number(u64),
    Fields(BTreeMap<String, Scalar>),
}

/// A holding as a caller read it (section 3.5): what one member of one group holds unread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holding {
    pub group: String,
    pub member: String,
    /// The first unread post.
    pub first: u64,
    pub revision: u64,
    pub epoch: u64,
    #[serde(default)]
    pub member_instance: u64,
    /// The copy the caller read was of a member whose machine could not be reached.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HoldingRevision {
    pub member_instance: u64,
    pub link_generation: u64,
    pub change: u64,
}

impl HoldingRevision {
    pub fn encode(self) -> String {
        format!("{:x}:{:x}:{:x}", self.member_instance, self.link_generation, self.change)
    }

    pub fn parse(text: &str) -> Option<Self> {
        let (instance, tail) = text.split_once(':')?;
        let (generation, change) = tail.split_once(':')?;
        Some(Self {
            member_instance: u64::from_str_radix(instance, 16).ok()?,
            link_generation: u64::from_str_radix(generation, 16).ok()?,
            change: u64::from_str_radix(change, 16).ok()?,
        })
    }
}

impl Serialize for HoldingRevision {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.encode())
    }
}

impl<'de> Deserialize<'de> for HoldingRevision {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).ok_or_else(|| serde::de::Error::custom("invalid holding revision"))
    }
}

/// The `expect` guard: fields of one pane with the values the caller saw, and a holding. A field
/// left out is not compared.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Expect {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<Want<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<Want<String>>,
    /// Kept as `maker` in a daemon's records of verbs, its name when they were first written.
    #[serde(rename = "maker", skip_serializing_if = "Option::is_none")]
    pub parent: Option<Want<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<Want<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compacting_itself: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_generation: Option<Want<u64>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub episodes: BTreeMap<Episode, EpisodeWant>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub holding: Option<Want<Holding>>,
}

/// An episode a pane is in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EpisodeFacts {
    pub number: Option<u64>,
    pub fields: BTreeMap<String, Scalar>,
}

/// What `expect` is compared with: one pane as the daemon that runs it has it now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneFacts {
    pub session: Option<String>,
    pub harness: Option<String>,
    pub parent: Option<String>,
    pub state: Option<String>,
    pub compacting_itself: bool,
    pub context_generation: Option<u64>,
    pub episodes: BTreeMap<Episode, EpisodeFacts>,
}

impl Expect {
    pub fn is_empty(&self) -> bool {
        *self == Expect::default()
    }

    /// The fields of the pane that are named, which leaves out a holding.
    pub fn pane_words(&self) -> Vec<GuardWord> {
        let named = [
            (GuardWord::Session, self.session.is_some()),
            (GuardWord::Harness, self.harness.is_some()),
            (GuardWord::Parent, self.parent.is_some()),
            (GuardWord::State, self.state.is_some()),
            (GuardWord::CompactingItself, self.compacting_itself.is_some()),
            (GuardWord::ContextGeneration, self.context_generation.is_some()),
        ];
        let fields = named.into_iter().filter(|(_, named)| *named).map(|(word, _)| word);
        fields.chain(self.episodes.keys().map(|episode| episode.word())).collect()
    }

    /// Only the episodes, each as a pane's own record can say it: that the pane is in none, or
    /// the episode's number. A table that gives no number is left out, since the record does
    /// not hold every field a caller can read of an episode.
    #[must_use]
    pub fn of_the_numbered_episodes(&self) -> Expect {
        let numbered = |wanted: &EpisodeWant| match wanted {
            EpisodeWant::Absent => Some(EpisodeWant::Absent),
            EpisodeWant::Number(number) => Some(EpisodeWant::Number(*number)),
            EpisodeWant::Fields(fields) => match fields.get("number") {
                Some(Scalar::Int(number)) => u64::try_from(*number).ok().map(EpisodeWant::Number),
                _ => None,
            },
        };
        let episodes = self
            .episodes
            .iter()
            .filter_map(|(episode, wanted)| Some((*episode, numbered(wanted)?)))
            .collect();
        Expect { episodes, ..Expect::default() }
    }

    /// Only the fields a pane's own record holds: no episode and no holding. A daemon checks
    /// these under the lock it types with, and the rest just before it takes that lock.
    #[must_use]
    pub fn of_the_record(&self) -> Expect {
        Expect { episodes: BTreeMap::new(), holding: None, ..self.clone() }
    }

    /// The first field of the pane that no longer has the value the caller saw. A holding is not
    /// a field of the pane: the home of its group checks it.
    pub fn check(&self, pane: &PaneFacts) -> Result<(), GuardWord> {
        let fields = [
            (GuardWord::Session, &self.session, &pane.session),
            (GuardWord::Harness, &self.harness, &pane.harness),
            (GuardWord::Parent, &self.parent, &pane.parent),
            (GuardWord::State, &self.state, &pane.state),
        ];
        for (word, wanted, now) in fields {
            if wanted.as_ref().is_some_and(|wanted| !wanted.holds(now.as_ref())) {
                return Err(word);
            }
        }
        if self.compacting_itself.is_some_and(|wanted| wanted != pane.compacting_itself) {
            return Err(GuardWord::CompactingItself);
        }
        let generation = pane.context_generation.as_ref();
        if self.context_generation.as_ref().is_some_and(|wanted| !wanted.holds(generation)) {
            return Err(GuardWord::ContextGeneration);
        }
        for (episode, wanted) in &self.episodes {
            let now = pane.episodes.get(episode);
            let holds = match (wanted, now) {
                (EpisodeWant::Absent, now) => now.is_none(),
                (EpisodeWant::Number(number), Some(now)) => now.number == Some(*number),
                (EpisodeWant::Fields(fields), Some(now)) => {
                    fields.iter().all(|(name, value)| now.field(name).as_ref() == Some(value))
                }
                (_, None) => false,
            };
            if !holds {
                return Err(episode.word());
            }
        }
        Ok(())
    }
}

impl EpisodeFacts {
    fn field(&self, name: &str) -> Option<Scalar> {
        if name == "number" {
            return self.number.and_then(|number| i64::try_from(number).ok()).map(Scalar::Int);
        }
        self.fields.get(name).cloned()
    }
}

/// The `unless` guard's words: conditions that refuse a verb as it is taken up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unless {
    Pending,
    OutOfReach,
    Holding,
}

impl Unless {
    pub fn word(self) -> GuardWord {
        match self {
            Unless::Pending => GuardWord::Pending,
            Unless::OutOfReach => GuardWord::OutOfReach,
            Unless::Holding => GuardWord::Holding,
        }
    }

    pub fn parse(word: &str) -> Option<Unless> {
        [Unless::Pending, Unless::OutOfReach, Unless::Holding]
            .into_iter()
            .find(|unless| unless.word().as_str() == word)
    }
}

/// Whether `verb` takes these guards, by section 4.3's table. The error names a guard it does
/// not take, which is a mistake in the call and not a guard that failed.
pub fn admits(verb: Verb, expect: &Expect, unless: &[Unless]) -> Result<(), GuardWord> {
    let (pane, holding, words): (bool, bool, &[Unless]) = match verb {
        Verb::Compact | Verb::Clear | Verb::Type | Verb::Send => {
            (true, false, &[Unless::Pending, Unless::Holding])
        }
        Verb::Close
        | Verb::Rename
        | Verb::Color
        | Verb::Quiet
        | Verb::MarkUnread
        | Verb::MarkSeen
        | Verb::Hide
        | Verb::Show
        | Verb::Restart
        | Verb::RestartType
        | Verb::Call
        | Verb::Adopt
        | Verb::New
        | Verb::CanvasOpen
        | Verb::CanvasWrite
        | Verb::PaneFocus
        | Verb::PaneMove
        | Verb::PaneSetRect
        | Verb::PaneResize
        | Verb::PaneSetFontSize
        | Verb::WindowNew
        | Verb::WindowClose
        | Verb::WindowForget
        | Verb::WindowFocus
        | Verb::WindowSetFrame
        | Verb::WindowSetSidebar
        | Verb::WorkspaceBatch
        | Verb::TabNew
        | Verb::TabFocus
        | Verb::TabReorder
        | Verb::TabRename
        | Verb::TabColor
        | Verb::TabClose
        | Verb::TabHide
        | Verb::TabZoom
        | Verb::TabUnzoom => (true, false, &[Unless::Holding]),
        Verb::Post => (true, true, &[Unless::Pending, Unless::Holding, Unless::OutOfReach]),
        Verb::Ring => (false, true, &[]),
        Verb::Reopen
        | Verb::GroupNew
        | Verb::GroupSet
        | Verb::GroupAdd
        | Verb::GroupRemove
        | Verb::GroupDelete
        | Verb::GroupPause
        | Verb::GroupResume
        | Verb::MsgOpen
        | Verb::MsgClose
        | Verb::ForwardAdd
        | Verb::ForwardRemove
        | Verb::ForwardOpen => (false, false, &[]),
    };
    if let (false, Some(word)) = (pane, expect.pane_words().first()) {
        return Err(*word);
    }
    if !holding && expect.holding.is_some() {
        return Err(GuardWord::Holding);
    }
    match unless.iter().find(|unless| !words.contains(unless)) {
        Some(unless) => Err(unless.word()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane() -> PaneFacts {
        PaneFacts {
            session: Some("s1".into()),
            harness: Some("claude".into()),
            state: Some("idle".into()),
            context_generation: Some(4),
            episodes: BTreeMap::from([(
                Episode::Rest,
                EpisodeFacts {
                    number: Some(7),
                    fields: BTreeMap::from([("reported".into(), Scalar::Bool(false))]),
                },
            )]),
            ..PaneFacts::default()
        }
    }

    #[test]
    fn a_field_left_out_is_not_compared() {
        assert_eq!(Expect::default().check(&pane()), Ok(()));
    }

    #[test]
    fn each_named_field_must_still_have_the_value_the_caller_saw() {
        let held = Expect {
            session: Some(Want::Is("s1".into())),
            parent: Some(Want::Absent),
            compacting_itself: Some(false),
            context_generation: Some(Want::Is(4)),
            ..Expect::default()
        };
        assert_eq!(held.check(&pane()), Ok(()));

        let cases = [
            (Expect { session: Some(Want::Is("s2".into())), ..held.clone() }, GuardWord::Session),
            (Expect { session: Some(Want::Absent), ..held.clone() }, GuardWord::Session),
            (
                Expect { harness: Some(Want::Is("codex".into())), ..held.clone() },
                GuardWord::Harness,
            ),
            (Expect { parent: Some(Want::Is("otter".into())), ..held.clone() }, GuardWord::Parent),
            (Expect { state: Some(Want::Is("working".into())), ..held.clone() }, GuardWord::State),
            (Expect { compacting_itself: Some(true), ..held.clone() }, GuardWord::CompactingItself),
            (
                Expect { context_generation: Some(Want::Is(5)), ..held.clone() },
                GuardWord::ContextGeneration,
            ),
        ];
        for (expect, failed) in cases {
            assert_eq!(expect.check(&pane()), Err(failed));
        }
    }

    #[test]
    fn the_numbered_episodes_keep_absence_and_numbers_and_drop_other_tables() {
        let table = |fields: &[(&str, Scalar)]| {
            EpisodeWant::Fields(
                fields.iter().map(|(name, value)| (name.to_string(), value.clone())).collect(),
            )
        };
        let expect = Expect {
            session: Some(Want::Is("s1".into())),
            episodes: BTreeMap::from([
                (Episode::Rest, EpisodeWant::Number(7)),
                (Episode::Block, EpisodeWant::Absent),
                (
                    Episode::Work,
                    table(&[("number", Scalar::Int(3)), ("reported", Scalar::Bool(true))]),
                ),
                (Episode::Wait, table(&[("reason", Scalar::Text("ci".into()))])),
            ]),
            ..Expect::default()
        };
        let numbered = expect.of_the_numbered_episodes();
        assert_eq!(numbered.session, None);
        assert_eq!(
            numbered.episodes,
            BTreeMap::from([
                (Episode::Rest, EpisodeWant::Number(7)),
                (Episode::Block, EpisodeWant::Absent),
                (Episode::Work, EpisodeWant::Number(3)),
            ])
        );
    }

    #[test]
    fn an_episode_is_compared_by_number_or_by_every_field_of_its_table() {
        let with = |wanted: EpisodeWant, episode: Episode| Expect {
            episodes: BTreeMap::from([(episode, wanted)]),
            ..Expect::default()
        };
        let table = |reported: bool| {
            EpisodeWant::Fields(BTreeMap::from([
                ("number".into(), Scalar::Int(7)),
                ("reported".into(), Scalar::Bool(reported)),
            ]))
        };
        assert_eq!(with(EpisodeWant::Number(7), Episode::Rest).check(&pane()), Ok(()));
        assert_eq!(with(table(false), Episode::Rest).check(&pane()), Ok(()));
        assert_eq!(with(EpisodeWant::Absent, Episode::Block).check(&pane()), Ok(()));

        assert_eq!(
            with(EpisodeWant::Number(8), Episode::Rest).check(&pane()),
            Err(GuardWord::Rest)
        );
        assert_eq!(with(table(true), Episode::Rest).check(&pane()), Err(GuardWord::Rest));
        assert_eq!(with(EpisodeWant::Absent, Episode::Rest).check(&pane()), Err(GuardWord::Rest));
        assert_eq!(
            with(EpisodeWant::Number(1), Episode::Block).check(&pane()),
            Err(GuardWord::Block)
        );
    }

    #[test]
    fn a_verb_takes_only_the_guards_of_its_row() {
        let pane = Expect { session: Some(Want::Is("s1".into())), ..Expect::default() };
        let holding = Expect {
            holding: Some(Want::Is(Holding {
                group: "g".into(),
                member: "otter".into(),
                first: 3,
                revision: 2,
                epoch: 1,
                member_instance: 7,
                stale: false,
            })),
            ..Expect::default()
        };
        let all = [Unless::Pending, Unless::Holding, Unless::OutOfReach];

        for verb in [Verb::Compact, Verb::Clear, Verb::Type, Verb::Send] {
            assert_eq!(admits(verb, &pane, &[Unless::Pending, Unless::Holding]), Ok(()));
            assert_eq!(admits(verb, &holding, &[]), Err(GuardWord::Holding));
            assert_eq!(admits(verb, &pane, &all), Err(GuardWord::OutOfReach));
        }
        assert_eq!(admits(Verb::Close, &pane, &[Unless::Holding]), Ok(()));
        assert_eq!(admits(Verb::Close, &pane, &[Unless::Pending]), Err(GuardWord::Pending));
        let both = Expect { holding: holding.holding.clone(), ..pane.clone() };
        assert_eq!(admits(Verb::Post, &both, &all), Ok(()));
        assert_eq!(admits(Verb::Ring, &holding, &[]), Ok(()));
        assert_eq!(admits(Verb::Ring, &pane, &[]), Err(GuardWord::Session));
        assert_eq!(admits(Verb::Ring, &holding, &[Unless::Holding]), Err(GuardWord::Holding));
    }
}
