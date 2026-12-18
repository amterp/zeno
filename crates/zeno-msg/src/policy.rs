use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::names::{HUMAN, check_addressee, check_group, is_human};
use crate::{Action, Refusal};

/// A group's rules (MIP-4, section 8; Fencil: messaging-group-policy-as-data), enforced by the
/// service, since a rule a prompt carries
/// has faded by turn 40 (section 9). Names are participants' names, a member on another machine
/// as `name@machine` in the group's home's name for it; `*` is anyone, and `@human` the human.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    /// Whom an unaddressed post wakes, by author; `*` is any author, or every member but the
    /// human. Waking the human interrupts a person (section 10), so a ring set does it only by
    /// naming `@human`.
    pub ring: BTreeMap<String, Vec<String>>,
    /// Whom an author may address, by author.
    pub allow: BTreeMap<String, Vec<String>>,
    /// Who may add or remove members and change the policy.
    pub membership: Vec<String>,
    /// Who may ask for immediate delivery in a group that waits for idle.
    #[serde(default, alias = "urgent")]
    pub may_override: Option<Vec<String>>,
    /// When a post reaches its recipients unless it says otherwise.
    #[serde(default)]
    pub delivery: Delivery,
    pub paused: bool,
}

/// When a post reaches an agent: at once, typed into its prompt or handed over by its hooks
/// mid-turn, or once it is idle. A group sets its own; a post may ask for the other (MIP-4,
/// section 8; Fencil: message-delivery-names).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Delivery {
    #[default]
    Now,
    WhenIdle,
}

impl Delivery {
    pub fn word(self) -> &'static str {
        match self {
            Self::Now => "now",
            Self::WhenIdle => "when_idle",
        }
    }
}

impl Default for Policy {
    fn default() -> Policy {
        let everyone = || BTreeMap::from([("*".to_string(), vec!["*".to_string()])]);
        Policy {
            ring: BTreeMap::from([("*".to_string(), vec!["*".to_string(), HUMAN.to_string()])]),
            allow: everyone(),
            membership: vec!["*".to_string()],
            may_override: None,
            delivery: Delivery::Now,
            paused: false,
        }
    }
}

/// Some of a policy's fields: what a declaration of defaults for new groups gives. A field left
/// out takes what is laid under it; one given, an empty list included, replaces it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PolicyFields {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ring: Option<BTreeMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow: Option<BTreeMap<String, Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub membership: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub may_override: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<Delivery>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
}

impl PolicyFields {
    /// `later`'s fields laid over these, field by field.
    fn overlay(&mut self, later: &PolicyFields) {
        let PolicyFields { ring, allow, membership, may_override, delivery, paused } = later;
        if ring.is_some() {
            self.ring.clone_from(ring);
        }
        if allow.is_some() {
            self.allow.clone_from(allow);
        }
        if membership.is_some() {
            self.membership.clone_from(membership);
        }
        if may_override.is_some() {
            self.may_override.clone_from(may_override);
        }
        self.delivery = delivery.or(self.delivery);
        self.paused = paused.or(self.paused);
    }

    /// `policy` with these fields laid over it.
    fn over(&self, mut policy: Policy) -> Policy {
        let PolicyFields { ring, allow, membership, may_override, delivery, paused } = self;
        if let Some(ring) = ring {
            policy.ring.clone_from(ring);
        }
        if let Some(allow) = allow {
            policy.allow.clone_from(allow);
        }
        if let Some(membership) = membership {
            policy.membership.clone_from(membership);
        }
        if may_override.is_some() {
            policy.may_override.clone_from(may_override);
        }
        policy.delivery = delivery.unwrap_or(policy.delivery);
        policy.paused = paused.unwrap_or(policy.paused);
        policy
    }
}

impl From<Policy> for PolicyFields {
    /// Every field of `policy`, so it replaces whatever lies under it, except a `may_override`
    /// that restricts nobody, which a declaration cannot give and is left out.
    fn from(policy: Policy) -> Self {
        let Policy { ring, allow, membership, may_override, delivery, paused } = policy;
        PolicyFields {
            ring: Some(ring),
            allow: Some(allow),
            membership: Some(membership),
            may_override,
            delivery: Some(delivery),
            paused: Some(paused),
        }
    }
}

/// What new groups start with, as plugins declared it (`docs/contracts.md`, section 5.10): a
/// default for every group and rules for groups of given names, each only the fields declared.
/// [`Policy::default`] lies under them all, so a group made before any declaration starts as one
/// made after a declaration that sets nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupDefaults {
    default: PolicyFields,
    named: BTreeMap<String, PolicyFields>,
}

impl GroupDefaults {
    pub fn new(
        default: PolicyFields,
        named: BTreeMap<String, PolicyFields>,
    ) -> Result<Self, String> {
        let check = |fields: &PolicyFields| {
            fields.over(Policy::default()).check().map_err(|error| match error {
                Refusal::BadName { name } => format!("invalid participant `{name}`"),
                other => other.code().to_string(),
            })
        };
        check(&default).map_err(|error| format!("default policy: {error}"))?;
        let mut groups = BTreeMap::new();
        for (name, fields) in named {
            check_group(&name).map_err(|_| format!("invalid group name `{name}`"))?;
            check(&fields).map_err(|error| format!("policy for `{name}`: {error}"))?;
            if groups.insert(name.to_ascii_lowercase(), fields).is_some() {
                return Err(format!("`{name}` is the same group name as another rule"));
            }
        }
        Ok(Self { default, named: groups })
    }

    /// `later`'s declaration laid over this one, field by field and rule by rule.
    pub fn overlay(&mut self, later: &Self) {
        self.default.overlay(&later.default);
        for (name, fields) in &later.named {
            self.named.entry(name.clone()).or_default().overlay(fields);
        }
    }

    /// The policy a new group called `name` starts with: the built-in default, the declared
    /// default over it, and the rule for its name over that.
    pub fn resolve(&self, name: Option<&str>) -> Policy {
        let policy = self.default.over(Policy::default());
        match name.and_then(|name| self.named.get(&name.to_ascii_lowercase())) {
            Some(rule) => rule.over(policy),
            None => policy,
        }
    }
}

impl Policy {
    pub(crate) fn member(&self, group: &str, name: &str, action: Action) -> Result<(), Refusal> {
        if self.permits(name) {
            return Ok(());
        }
        Err(Refusal::NotPermitted {
            name: name.to_string(),
            group: group.to_string(),
            action,
            permitted: self.membership.clone(),
        })
    }

    pub(crate) fn delivery_for(
        &self,
        group: &str,
        author: &str,
        addressees: &[String],
        requested: Option<Delivery>,
    ) -> Result<Delivery, Refusal> {
        let delivery = requested.unwrap_or(self.delivery);
        if self.delivery == Delivery::WhenIdle
            && delivery == Delivery::Now
            && let Some(allowed) = &self.may_override
            && !names(allowed, role(author))
        {
            return Err(Refusal::Policy {
                group: group.to_string(),
                may_override: allowed.clone(),
            });
        }
        if let Some(addressee) = addressees.iter().find(|name| !self.allows(author, name)) {
            return Err(Refusal::NotAllowed {
                addressee: addressee.clone(),
                group: group.to_string(),
                allowed: self.allowed(author),
            });
        }
        Ok(delivery)
    }

    /// Whether an unaddressed post by `author` wakes `member`. Never the author itself.
    pub(crate) fn rings(&self, author: &str, member: &str) -> bool {
        let (author, member) = (role(author), role(member));
        author != member
            && by_author(&self.ring, author)
                .iter()
                .any(|each| each == member || (each == "*" && member != HUMAN))
    }

    /// Whether `author` may address `addressee`.
    pub(crate) fn allows(&self, author: &str, addressee: &str) -> bool {
        names(by_author(&self.allow, role(author)), role(addressee))
    }

    /// Whom `author` may address, as the policy spells it.
    pub(crate) fn allowed(&self, author: &str) -> Vec<String> {
        by_author(&self.allow, role(author)).to_vec()
    }

    /// Whether `name` may add or remove members, itself included, and change the policy.
    pub(crate) fn permits(&self, name: &str) -> bool {
        names(&self.membership, role(name))
    }

    /// Every name the policy holds, which must each be a participant's name, here or on
    /// another machine, `*`, or `@human`.
    pub(crate) fn check(&self) -> Result<(), Refusal> {
        let keys = self.ring.keys().chain(self.allow.keys());
        let sets = self.ring.values().chain(self.allow.values()).flatten();
        let may_override = self.may_override.iter().flatten();
        for name in keys.chain(sets).chain(&self.membership).chain(may_override) {
            if name != "*" {
                check_addressee(name)?;
            }
        }
        Ok(())
    }
}

/// The name a policy knows a participant by: the human on another machine, `@human@laptop`,
/// is `@human`, like `*` a role rather than a participant (MIP-4, section 11; Fencil:
/// messaging-human-participant-and-home).
fn role(name: &str) -> &str {
    if is_human(name) { HUMAN } else { name }
}

/// The set a map gives `author`, or failing that the one it gives `*`.
fn by_author<'a>(map: &'a BTreeMap<String, Vec<String>>, author: &str) -> &'a [String] {
    map.get(author).or_else(|| map.get("*")).map_or(&[], Vec::as_slice)
}

fn names(set: &[String], name: &str) -> bool {
    set.iter().any(|each| each == "*" || each == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_rings_everyone_but_the_author() {
        let policy = Policy::default();
        assert!(policy.rings("a", "b"));
        assert!(policy.rings("a", "@human"));
        assert!(!policy.rings("a", "a"));
    }

    #[test]
    fn a_ring_set_rings_the_human_only_by_name() {
        let policy = directed();
        assert!(policy.rings("director", "builder"));
        assert!(!policy.rings("director", "@human"));
        assert!(policy.rings("@human", "director"));
    }

    #[test]
    fn a_directed_ring_wakes_only_the_director() {
        let policy = Policy {
            ring: BTreeMap::from([
                ("director".to_string(), vec!["*".to_string()]),
                ("*".to_string(), vec!["director".to_string()]),
            ]),
            ..Policy::default()
        };
        assert!(policy.rings("director", "builder"));
        assert!(policy.rings("builder", "director"));
        assert!(!policy.rings("builder", "critic"));
    }

    fn directed() -> Policy {
        let set = |names: &[&str]| names.iter().map(ToString::to_string).collect::<Vec<_>>();
        Policy {
            ring: BTreeMap::from([
                ("director".to_string(), set(&["*"])),
                ("*".to_string(), set(&["director"])),
            ]),
            allow: BTreeMap::from([
                ("director".to_string(), set(&["*"])),
                ("@human".to_string(), set(&["*"])),
                ("*".to_string(), set(&["director", "@human"])),
            ]),
            membership: set(&["director", "@human"]),
            may_override: Some(set(&["director", "@human"])),
            delivery: Delivery::WhenIdle,
            paused: false,
        }
    }

    #[test]
    fn the_human_on_another_machine_is_the_human_to_a_policy() {
        let policy = directed();
        assert!(!policy.rings("director", "@human@laptop"));
        assert!(Policy::default().rings("critic", "@human@laptop"));
        assert!(policy.allows("builder", "@human@laptop"));
        assert!(policy.permits("@human@laptop"));
        assert!(!policy.permits("builder@laptop"));
    }

    #[test]
    fn a_directed_member_may_address_only_the_director_and_the_human() {
        let policy = directed();
        assert!(policy.allows("builder", "director"));
        assert!(policy.allows("builder", "@human"));
        assert!(!policy.allows("builder", "critic"));
        assert!(policy.allows("director", "critic"));
        assert!(policy.allows("@human", "critic"));
    }

    #[test]
    fn only_those_named_in_membership_may_change_it() {
        let policy = directed();
        assert!(policy.permits("director"));
        assert!(policy.permits("@human"));
        assert!(!policy.permits("builder"));
        assert!(Policy::default().permits("builder"));
    }

    #[test]
    fn only_immediate_delivery_against_a_when_idle_group_requires_permission() {
        let policy = Policy { delivery: Delivery::WhenIdle, ..directed() };
        let asks =
            |policy: &Policy, author, mode| policy.delivery_for("g", author, &[], Some(mode));
        assert_eq!(asks(&policy, "director", Delivery::Now), Ok(Delivery::Now));
        assert_eq!(asks(&policy, "@human@laptop", Delivery::Now), Ok(Delivery::Now));
        assert!(matches!(asks(&policy, "builder", Delivery::Now), Err(Refusal::Policy { .. })));
        let policy = Policy { delivery: Delivery::Now, ..policy };
        assert_eq!(asks(&policy, "builder", Delivery::WhenIdle), Ok(Delivery::WhenIdle));
        let policy = Policy { may_override: None, delivery: Delivery::WhenIdle, ..policy };
        assert_eq!(asks(&policy, "builder", Delivery::Now), Ok(Delivery::Now));
    }

    fn named(names: &[&str]) -> Vec<String> {
        names.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn declarations_merge_field_by_field_and_a_named_rule_lies_over_the_default() {
        let mut merged = GroupDefaults::new(
            PolicyFields {
                delivery: Some(Delivery::WhenIdle),
                may_override: Some(named(&["director"])),
                ..PolicyFields::default()
            },
            BTreeMap::new(),
        )
        .unwrap();
        let later = GroupDefaults::new(
            PolicyFields { may_override: Some(Vec::new()), ..PolicyFields::default() },
            BTreeMap::from([(
                "Review".to_string(),
                PolicyFields { delivery: Some(Delivery::Now), ..PolicyFields::default() },
            )]),
        )
        .unwrap();
        merged.overlay(&later);

        let default = merged.resolve(None);
        assert_eq!(default.delivery, Delivery::WhenIdle, "a field left out is not replaced");
        assert_eq!(default.may_override, Some(Vec::new()), "an empty list replaces");
        let review = merged.resolve(Some("review"));
        assert_eq!(review.delivery, Delivery::Now);
        assert_eq!(review.may_override, Some(Vec::new()), "the rule keeps the default's field");
        assert_eq!(GroupDefaults::default().resolve(Some("review")), Policy::default());
    }

    #[test]
    fn a_policy_naming_what_no_participant_could_be_called_is_refused() {
        let mut policy = directed();
        assert_eq!(policy.check(), Ok(()));
        policy.membership.push("critic@devenv".to_string());
        assert_eq!(policy.check(), Ok(()));
        policy.membership.push("two words".to_string());
        assert_eq!(policy.check(), Err(Refusal::BadName { name: "two words".to_string() }));
    }
}
