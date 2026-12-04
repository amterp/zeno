//! Delegated attachment tokens (`MUSTER_PANE_TOKEN`).
//!
//! Harnesses split into a thin terminal client in a pane and a detached worker in another process
//! group (such as OpenCode `serve`/`attach`, Codex app-server, or Pi RPC mode) cannot be
//! attributed through the process-group walk. The pane's foreground agent mints a bearer token
//! bound to its own process (`pid` and start time) and current attachment, and passes that token
//! to the worker.
//!
//! Plaintext tokens are generated from the OS CSPRNG, returned once to the minter, and never
//! stored, logged, or included in error messages: this store keeps only SHA-256 digests and
//! compares them in constant time.

use std::fmt;
use std::fmt::Write as _;

use flexid::{OsRandom, RandomSource};
use muster_daemon_proto::handoff;
use sha2::{Digest, Sha256};

const TOKEN_PREFIX: &str = "mdt_";
const TOKEN_BYTES: usize = 32;
const ATTACHMENT_BYTES: usize = 128;
const MAX_PER_PANE: usize = 64;

/// A verified delegated attachment returned by [`Delegations::authenticate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Authenticated {
    pub(crate) id: u64,
    pub(crate) pane: String,
    pub(crate) agent: String,
}

/// One active delegated attachment bound to a terminal client process.
#[derive(Clone)]
struct Grant {
    id: u64,
    token_hash: [u8; 32],
    pane: String,
    agent: String,
    attachment: String,
    client_pid: i32,
    client_process_start_stamp: u64,
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant")
            .field("id", &self.id)
            .field("token_hash", &"<redacted>")
            .field("pane", &self.pane)
            .field("agent", &self.agent)
            .field("attachment", &self.attachment)
            .field("client_pid", &self.client_pid)
            .field("client_process_start_stamp", &self.client_process_start_stamp)
            .finish()
    }
}

/// Active delegated attachments held in memory for the life of this daemon (and carried across
/// live daemon handoff as SHA-256 hashes, never persisted to disk).
#[derive(Debug, Default)]
pub(crate) struct Delegations {
    next_id: u64,
    entries: Vec<Grant>,
}

impl Delegations {
    fn alloc_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Mints a new token for `(pane, attachment)` bound to `(client_pid, client_process_start_stamp)`.
    /// Replaces and immediately revokes any previous token for the same `(pane, attachment)`,
    /// returning the new token together with any grant IDs revoked or pruned.
    pub(crate) fn mint(
        &mut self,
        pane: String,
        agent: String,
        attachment: String,
        client_pid: i32,
        client_process_start_stamp: u64,
        process_started: impl Fn(i32) -> Option<u64>,
    ) -> Result<(String, Vec<u64>), String> {
        validate_attachment(&attachment)?;
        let mut revoked = self.prune_dead(&process_started);
        self.entries.retain(|entry| {
            let replaced = entry.pane == pane && entry.attachment == attachment;
            if replaced {
                revoked.push(entry.id);
            }
            !replaced
        });
        let for_pane = self.entries.iter().filter(|entry| entry.pane == pane).count();
        if for_pane >= MAX_PER_PANE {
            return Err(format!(
                "pane {pane} already holds {MAX_PER_PANE} delegated attachments; revoke unused \
                 ones first"
            ));
        }
        let token = generate_token()?;
        let token_hash = hash_token(&token);
        let id = self.alloc_id();
        self.entries.push(Grant {
            id,
            token_hash,
            pane,
            agent,
            attachment,
            client_pid,
            client_process_start_stamp,
        });
        Ok((token, revoked))
    }

    /// Verifies `token` in constant time and checks that its pane and bound client process are
    /// still alive. Never logs or echoes `token`.
    pub(crate) fn authenticate(
        &mut self,
        token: &str,
        is_live_pane: impl Fn(&str) -> bool,
        process_started: impl Fn(i32) -> Option<u64>,
    ) -> Result<Authenticated, String> {
        let presented_hash = hash_token(token);
        let matched = self.find_index(&presented_hash);
        let Some(index) = matched else {
            return Err("delegated attachment token is invalid or revoked".to_string());
        };
        let entry = &self.entries[index];
        if !is_live_pane(&entry.pane)
            || process_started(entry.client_pid) != Some(entry.client_process_start_stamp)
        {
            self.entries.remove(index);
            return Err(
                "delegated attachment token has expired (its terminal client or pane ended)"
                    .to_string(),
            );
        }
        Ok(Authenticated { id: entry.id, pane: entry.pane.clone(), agent: entry.agent.clone() })
    }

    /// Re-checks that a previously authenticated grant is still active and its bound terminal
    /// client and pane are still alive.
    pub(crate) fn is_active(
        &mut self,
        auth: &Authenticated,
        is_live_pane: impl Fn(&str) -> bool,
        process_started: impl Fn(i32) -> Option<u64>,
    ) -> bool {
        let Some(index) =
            self.entries.iter().position(|entry| entry.id == auth.id && entry.pane == auth.pane)
        else {
            return false;
        };
        let entry = &self.entries[index];
        if !is_live_pane(&entry.pane)
            || process_started(entry.client_pid) != Some(entry.client_process_start_stamp)
        {
            self.entries.remove(index);
            return false;
        }
        true
    }

    /// Revokes the attachment identified by `token`. Refuses if `token` is invalid, already
    /// revoked, or bound to a dead client/pane. Also returns any removed grant id so pending
    /// waits can be cancelled immediately.
    pub(crate) fn revoke_by_token(
        &mut self,
        token: &str,
        is_live_pane: impl Fn(&str) -> bool,
        process_started: impl Fn(i32) -> Option<u64>,
    ) -> (Result<String, String>, Vec<u64>) {
        let presented_hash = hash_token(token);
        let matched = self.find_index(&presented_hash);
        let Some(index) = matched else {
            return (
                Err("delegated attachment token is invalid or already revoked".to_string()),
                Vec::new(),
            );
        };
        let entry = self.entries.remove(index);
        let revoked = vec![entry.id];
        if !is_live_pane(&entry.pane)
            || process_started(entry.client_pid) != Some(entry.client_process_start_stamp)
        {
            return (
                Err("delegated attachment token has expired (its terminal client or pane ended)"
                    .to_string()),
                revoked,
            );
        }
        (Ok(entry.pane), revoked)
    }

    /// Revokes either all attachments for `pane` (when `all` is true) or the single
    /// `(pane, attachment)` entry. Returns `(removed_for_pane, revoked_ids)` where `revoked_ids`
    /// includes both matched grants and any expired grants pruned during the call.
    pub(crate) fn revoke_for_pane(
        &mut self,
        pane: &str,
        attachment: &str,
        all: bool,
        process_started: impl Fn(i32) -> Option<u64>,
    ) -> Result<(usize, Vec<u64>), String> {
        if !all {
            validate_attachment(attachment)?;
        }
        let mut revoked = self.prune_dead(&process_started);
        let mut removed = 0usize;
        self.entries.retain(|entry| {
            let drop_entry = entry.pane == pane && (all || entry.attachment == attachment);
            if drop_entry {
                removed += 1;
                revoked.push(entry.id);
            }
            !drop_entry
        });
        Ok((removed, revoked))
    }

    /// Drops every delegated attachment bound to `pane` (called when a pane closes or ends).
    pub(crate) fn remove_pane(&mut self, pane: &str) {
        self.entries.retain(|entry| entry.pane != pane);
    }

    /// Serializes active attachments for `pane` (hashes only, never plaintext tokens) for live
    /// daemon handoff.
    pub(crate) fn export_pane(&self, pane: &str) -> Vec<handoff::DelegatedAttachment> {
        self.entries
            .iter()
            .filter(|entry| entry.pane == pane)
            .map(|entry| handoff::DelegatedAttachment {
                token_hash: entry.token_hash.to_vec(),
                agent: entry.agent.clone(),
                attachment: entry.attachment.clone(),
                client_pid: entry.client_pid,
                client_process_start_stamp: entry.client_process_start_stamp,
            })
            .collect()
    }

    /// Adopts handed-over attachments for `pane`, ignoring malformed hashes or dead clients.
    pub(crate) fn adopt_pane(
        &mut self,
        pane: &str,
        handed: Vec<handoff::DelegatedAttachment>,
        process_started: impl Fn(i32) -> Option<u64>,
    ) {
        for item in handed {
            let Ok(token_hash) = <[u8; 32]>::try_from(item.token_hash.as_slice()) else {
                continue;
            };
            if validate_attachment(&item.attachment).is_err() {
                continue;
            }
            if process_started(item.client_pid) != Some(item.client_process_start_stamp) {
                continue;
            }
            self.entries
                .retain(|entry| !(entry.pane == pane && entry.attachment == item.attachment));
            let id = self.alloc_id();
            self.entries.push(Grant {
                id,
                token_hash,
                pane: pane.to_string(),
                agent: item.agent,
                attachment: item.attachment,
                client_pid: item.client_pid,
                client_process_start_stamp: item.client_process_start_stamp,
            });
        }
    }

    /// Scans every entry using constant-time 32-byte comparison without short-circuiting.
    fn find_index(&self, presented_hash: &[u8; 32]) -> Option<usize> {
        let mut found: Option<usize> = None;
        for (index, entry) in self.entries.iter().enumerate() {
            if constant_time_eq(&entry.token_hash, presented_hash) {
                found = Some(index);
            }
        }
        found
    }

    fn prune_dead(&mut self, process_started: &impl Fn(i32) -> Option<u64>) -> Vec<u64> {
        let mut pruned = Vec::new();
        self.entries.retain(|entry| {
            let alive = process_started(entry.client_pid) == Some(entry.client_process_start_stamp);
            if !alive {
                pruned.push(entry.id);
            }
            alive
        });
        pruned
    }
}

fn generate_token() -> Result<String, String> {
    let mut random = [0u8; TOKEN_BYTES];
    OsRandom
        .fill_bytes(&mut random)
        .map_err(|error| format!("could not generate delegated attachment token: {error}"))?;
    let mut token = String::with_capacity(TOKEN_PREFIX.len() + TOKEN_BYTES * 2);
    token.push_str(TOKEN_PREFIX);
    for byte in random {
        let _ = write!(&mut token, "{byte:02x}");
    }
    Ok(token)
}

fn hash_token(token: &str) -> [u8; 32] {
    let digest = Sha256::digest(token.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn constant_time_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for index in 0..32 {
        diff |= a[index] ^ b[index];
    }
    std::hint::black_box(diff) == 0
}

fn validate_attachment(attachment: &str) -> Result<(), String> {
    if attachment.len() > ATTACHMENT_BYTES {
        return Err(format!(
            "attachment name is {} bytes, and must be at most {ATTACHMENT_BYTES}",
            attachment.len()
        ));
    }
    if attachment.chars().any(char::is_control) {
        return Err("attachment name must not contain control characters".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mint_produces_prefixed_random_tokens_and_redacts_debug() {
        let mut store = Delegations::default();
        let (t1, _) = store
            .mint("p1".into(), "claude".into(), String::new(), 100, 999, |_| Some(999))
            .unwrap();
        let (t2, _) = store
            .mint("p2".into(), "claude".into(), String::new(), 101, 888, |_| Some(888))
            .unwrap();
        assert!(t1.starts_with(TOKEN_PREFIX));
        assert_eq!(t1.len(), TOKEN_PREFIX.len() + TOKEN_BYTES * 2);
        assert_ne!(t1, t2);
        let debug = format!("{store:?}");
        assert!(!debug.contains(&t1), "debug output leaked plaintext token");
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn minting_same_attachment_replaces_and_revokes_the_prior_token() {
        let mut store = Delegations::default();
        let alive = |pid| (pid == 42).then_some(700);
        let (old, revoked0) =
            store.mint("p1".into(), "claude".into(), String::new(), 42, 700, alive).unwrap();
        assert!(revoked0.is_empty());
        let old_auth = store.authenticate(&old, |_| true, alive).unwrap();
        let (new, revoked1) =
            store.mint("p1".into(), "claude".into(), String::new(), 42, 700, alive).unwrap();
        assert_ne!(old, new);
        assert_eq!(revoked1, vec![old_auth.id]);
        assert!(!store.is_active(&old_auth, |_| true, alive));
        assert!(store.authenticate(&old, |_| true, alive).is_err(), "replaced token must fail");
        let auth = store.authenticate(&new, |_| true, alive).unwrap();
        assert_eq!(auth.pane, "p1");
        assert_eq!(auth.agent, "claude");
        assert!(store.is_active(&auth, |_| true, alive));
    }

    #[test]
    fn token_dies_with_client_pid_start_time_mismatch_or_closed_pane() {
        let mut store = Delegations::default();
        let (token, _) = store
            .mint("p1".into(), "claude".into(), String::new(), 42, 700, |_| Some(700))
            .unwrap();

        // PID reused by a newer process with a different start time.
        assert!(store.authenticate(&token, |_| true, |_| Some(701)).is_err());
        // Dead entry was pruned; even if start time later matches, it stays dead.
        assert!(store.authenticate(&token, |_| true, |_| Some(700)).is_err());

        let (token2, _) = store
            .mint("p1".into(), "claude".into(), String::new(), 42, 700, |_| Some(700))
            .unwrap();
        store.remove_pane("p1");
        assert!(store.authenticate(&token2, |_| true, |_| Some(700)).is_err());
    }

    #[test]
    fn distinct_attachments_coexist_and_handoff_preserves_hashes_only() {
        let mut store = Delegations::default();
        let alive = |pid| match pid {
            10 => Some(100),
            20 => Some(200),
            _ => None,
        };
        let (ta, _) = store.mint("p1".into(), "claude".into(), "a".into(), 10, 100, alive).unwrap();
        let (tb, _) = store.mint("p2".into(), "codex".into(), "b".into(), 20, 200, alive).unwrap();
        let exported = store.export_pane("p1");
        assert_eq!(exported.len(), 1);
        assert_ne!(exported[0].token_hash, ta.as_bytes());

        let mut successor = Delegations::default();
        successor.adopt_pane("p1", exported, alive);
        let auth = successor.authenticate(&ta, |p| p == "p1", alive).unwrap();
        assert_eq!(auth.pane, "p1");
        assert_eq!(auth.agent, "claude");
        assert!(successor.authenticate(&tb, |_| true, alive).is_err());
    }

    #[test]
    fn invalid_token_error_never_echoes_secret() {
        let mut store = Delegations::default();
        let secret = "mdt_super_secret_probe_value_0123456789";
        let err = store.authenticate(secret, |_| true, |_| None).unwrap_err();
        assert!(!err.contains(secret), "error message echoed token: {err}");
    }
}
