//! The id a window gives each card it draws, which the shell holds a draft and a pick under.

use std::fmt;

/// Names one card across every daemon a window follows, and across their restarts.
///
/// A generation is unique only within one run of its daemon, so the id carries that run
/// (`Welcome.instance`) as well: a daemon that restarts counts generations from 1 again, and
/// without the run a new card could take an old one's id and inherit its draft. The shell treats
/// the id as opaque.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CardId {
    pub daemon: String,
    pub instance: u64,
    pub generation: u64,
}

impl CardId {
    pub fn parse(id: &str) -> Option<CardId> {
        let (instance, rest) = id.split_once('.')?;
        let (generation, daemon) = rest.split_once('@')?;
        Some(CardId {
            daemon: daemon.to_string(),
            instance: u64::from_str_radix(instance, 16).ok()?,
            generation: generation.parse().ok()?,
        })
    }
}

impl fmt::Display for CardId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:x}.{}@{}", self.instance, self.generation, self.daemon)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restarted_daemon_cannot_reuse_a_cards_id() {
        let before = CardId { daemon: "laptop".into(), instance: 7, generation: 1 };
        let after = CardId { instance: 8, ..before.clone() };
        assert_ne!(before.to_string(), after.to_string());
    }

    #[test]
    fn an_id_reads_back_whatever_the_daemon_is_called() {
        for daemon in ["laptop", "dev.example@corp", ""] {
            let id = CardId { daemon: daemon.into(), instance: u64::MAX, generation: 42 };
            assert_eq!(CardId::parse(&id.to_string()), Some(id));
        }
        assert_eq!(CardId::parse("nonsense"), None);
    }
}
