//! A group kept on a linked machine, as this daemon's API shows it without joining it (MIP-10,
//! section 6; Fencil: public-api-reads-every-linked-group): the far daemon's own account of the
//! group, in this daemon's names. It turns names
//! as the link turns a replica's (`muster_msg::Peer`), so a followed group and a replica of the
//! same group read alike: the group is `name@machine`, the far machine's members gain its name,
//! and this machine's lose theirs.

use muster_api as api;
use muster_msg::{HUMAN, Peer};

/// What this daemon calls `group`, kept on the machine `peer` names.
pub(super) fn name(peer: &Peer, group: &str) -> String {
    format!("{group}@{}", peer.name)
}

/// `group`, as the daemon whose identity is `daemon` keeps it, in this daemon's names. The
/// human's place in it is this daemon's to say, and a followed group makes nobody a member, so
/// it has none.
pub(super) fn group(peer: &Peer, daemon: &str, group: &api::Group) -> api::Group {
    api::Group {
        group: name(peer, &group.group),
        home: Some(api::Home { daemon: daemon.to_string(), machine: peer.name.clone() }),
        members: group.members.iter().map(|member| peer.inward(member)).collect(),
        policy: group.policy.as_ref().map(|policy| self::policy(peer, policy)),
        human_place: None,
        ..group.clone()
    }
}

/// One of a followed group's entries, in this daemon's names.
pub(super) fn entry(peer: &Peer, entry: api::Entry) -> api::Entry {
    use api::entry::What;
    let what = entry.what.map(|what| match what {
        What::Post(post) => What::Post(api::Post {
            author: peer.inward(&post.author),
            to: post.to.iter().map(|name| peer.inward(name)).collect(),
            ..post
        }),
        What::Made(made) => What::Made(api::Made { by: peer.inward(&made.by) }),
        What::Joined(joined) => What::Joined(api::Joined { who: peer.inward(&joined.who) }),
        What::Left(left) => What::Left(api::Left { who: peer.inward(&left.who) }),
        What::Changed(changed) => What::Changed(api::Changed {
            by: peer.inward(&changed.by),
            policy: changed.policy.as_ref().map(|policy| self::policy(peer, policy)),
            ..changed
        }),
    });
    api::Entry { what, ..entry }
}

/// A policy's names turned like any other, but for `*` and `@human`, which name roles rather
/// than participants.
fn policy(peer: &Peer, policy: &api::Policy) -> api::Policy {
    let name = |name: &String| {
        if name == "*" || name == HUMAN { name.clone() } else { peer.inward(name) }
    };
    let names = |names: &[String]| names.iter().map(name).collect::<Vec<_>>();
    let table = |table: &std::collections::HashMap<String, api::Names>| {
        table
            .iter()
            .map(|(author, set)| (name(author), api::Names { names: names(&set.names) }))
            .collect()
    };
    api::Policy {
        ring: table(&policy.ring),
        allow: table(&policy.allow),
        membership: names(&policy.membership),
        may_override: policy
            .may_override
            .as_ref()
            .map(|set| api::Names { names: names(&set.names) }),
        delivery: policy.delivery,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer() -> Peer {
        Peer { name: "winbox".to_string(), calls_us: "mac".to_string() }
    }

    #[test]
    fn a_followed_group_reads_as_a_replica_of_it_would() {
        let kept = api::Group {
            group: "pair".to_string(),
            members: vec!["builder".to_string(), "@human@mac".to_string(), "otter@mac".to_string()],
            latest: 7,
            human_place: Some(3),
            ..api::Group::default()
        };
        let shown = group(&peer(), "dwin", &kept);
        assert_eq!(shown.group, "pair@winbox");
        assert_eq!(shown.members, ["builder@winbox", "@human", "otter"]);
        assert_eq!(shown.home, Some(api::Home { daemon: "dwin".into(), machine: "winbox".into() }));
        assert_eq!((shown.latest, shown.human_place), (7, None));
    }

    #[test]
    fn a_post_names_its_author_and_addressees_here() {
        let post = api::Entry {
            number: 2,
            what: Some(api::entry::What::Post(api::Post {
                author: "builder".to_string(),
                to: vec!["critic".to_string(), "otter@mac".to_string()],
                body: "rebased".to_string(),
                ..api::Post::default()
            })),
            ..api::Entry::default()
        };
        let Some(api::entry::What::Post(post)) = entry(&peer(), post).what else { panic!() };
        assert_eq!(post.author, "builder@winbox");
        assert_eq!(post.to, ["critic@winbox", "otter"]);
        assert_eq!(post.body, "rebased");
    }
}
