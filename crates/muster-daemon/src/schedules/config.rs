use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use super::{MAX_SCHEDULES, Record, Reply, Schedules, Shared, Source, State, Told, When};
use super::{clock, fields, log, not_saved, rules, system_utc_offset_s, tell};
use muster_daemon_proto::{ConfigSchedule, SetConfigSchedules};

impl Schedules {
    pub(crate) fn set_config(&self, shared: &Arc<Shared>, set: SetConfigSchedules) -> Reply {
        if let Err(why) = rules::check_id(&set.source_install) {
            return Reply::refused(format!("invalid schedule source: {why}"));
        }
        if set.schedules.len() > MAX_SCHEDULES {
            return Reply::refused(format!("this daemon keeps at most {MAX_SCHEDULES} schedules"));
        }
        let home = shared.lock().run_places().home;
        let now_ms = clock::now_ms();
        let wanted = match definitions(set.schedules, &set.source_install, &home, now_ms) {
            Ok(wanted) => wanted,
            Err(why) => return Reply::refused(why),
        };
        let mut held = self.held();
        if let Some(refused) = self.closed(&held) {
            return refused;
        }
        let (next, removed_runner, collisions) =
            reconciled(&held.records, wanted, &set.source_install);
        if next.iter().filter(|record| record.state == State::Pending).count() > MAX_SCHEDULES {
            return Reply::refused(format!("this daemon keeps at most {MAX_SCHEDULES} schedules"));
        }
        if next != held.records {
            let before = std::mem::replace(&mut held.records, next);
            if let Err(error) = self.save(&held) {
                held.records = before;
                return not_saved(&self.path, &error);
            }
            held.orphans |= removed_runner;
            self.nudge();
        }
        drop(held);

        if collisions.is_empty() {
            return Reply::done();
        }
        let ids = collisions.join(", ");
        let why = format!(
            "Muster skipped the config schedules already held as runtime schedules: {ids}. \
             Rename them in config.toml or cancel the runtime schedules and reload."
        );
        log::warn(
            "schedule.config_collision",
            fields! { "source_install" => &set.source_install, "ids" => &ids },
        );
        tell(shared, &Told { id: ids, body: why.clone() });
        Reply::refused(why)
    }
}

fn definitions(
    schedules: Vec<ConfigSchedule>,
    install: &str,
    home: &Path,
    now_ms: u64,
) -> Result<BTreeMap<String, Record>, String> {
    let mut wanted = BTreeMap::new();
    for schedule in schedules {
        let id = schedule.id.clone();
        let record = definition(schedule, install, home, now_ms)
            .map_err(|why| format!("config schedule {id:?}: {why}"))?;
        if wanted.insert(id.clone(), record).is_some() {
            return Err(format!("two config schedules have the id {id:?}"));
        }
    }
    Ok(wanted)
}

fn definition(
    schedule: ConfigSchedule,
    install: &str,
    home: &Path,
    now_ms: u64,
) -> Result<Record, String> {
    rules::check_id(&schedule.id)?;
    rules::check_command(&schedule.argv)?;
    let next_due_at_ms = rules::Cron::parse(&schedule.cron)?
        .next_after(now_ms, &system_utc_offset_s)
        .ok_or_else(|| "that cron expression takes no time in the next 29 years".to_string())?;
    let cwd = match schedule.cwd.as_deref() {
        None => home.to_path_buf(),
        Some(path) if path.starts_with("~/") => home.join(path[2..].trim_start_matches('/')),
        Some(path) => Path::new(path).to_path_buf(),
    };
    let cwd = cwd.to_string_lossy().into_owned();
    if !Path::new(&cwd).is_absolute() || cwd.contains('\0') {
        return Err(format!("`{cwd}` is not a whole path to run the command in"));
    }
    Ok(Record {
        id: schedule.id,
        source: Source::Config,
        source_install: Some(install.to_string()),
        when: When::Cron(schedule.cron),
        catch_up_ms: schedule.catch_up_ms,
        argv: schedule.argv,
        cwd,
        pane: None,
        window_socket: None,
        created_at_ms: now_ms,
        next_due_at_ms: Some(next_due_at_ms),
        state: State::Pending,
        running: None,
        last_run: None,
        last_missed_at_ms: None,
        missed_count: 0,
        skipped_running_count: 0,
        consecutive_failures: 0,
        runs: 0,
    })
}

fn reconciled(
    records: &[Record],
    mut wanted: BTreeMap<String, Record>,
    install: &str,
) -> (Vec<Record>, bool, Vec<String>) {
    let runtime_ids: BTreeSet<_> = records
        .iter()
        .filter(|record| record.source == Source::Runtime && record.holds_id())
        .map(|record| &record.id)
        .collect();
    let mut collisions = Vec::new();
    wanted.retain(|id, _| {
        let collision = runtime_ids.contains(id);
        if collision {
            collisions.push(id.clone());
        }
        !collision
    });
    let mut removed_runner = false;
    let mut next = Vec::with_capacity(records.len());
    for record in records {
        if record.source != Source::Config || record.source_install.as_deref() != Some(install) {
            next.push(record.clone());
            continue;
        }
        if let Some(definition) = wanted.remove(&record.id) {
            let mut record = record.clone();
            if definition.when != record.when
                || definition.argv != record.argv
                || definition.cwd != record.cwd
                || definition.catch_up_ms != record.catch_up_ms
            {
                record.when = definition.when;
                record.argv = definition.argv;
                record.cwd = definition.cwd;
                record.catch_up_ms = definition.catch_up_ms;
                record.next_due_at_ms = definition.next_due_at_ms;
            }
            next.push(record);
        } else {
            removed_runner |= record.running.is_some();
        }
    }
    next.extend(wanted.into_values());
    (next, removed_runner, collisions)
}
