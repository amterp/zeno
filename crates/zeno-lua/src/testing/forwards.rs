//! The SSH forwards `zeno.forward.list` finds in a test.

use crate::host::Json;

pub(super) fn project(given: &[Json]) -> Result<Vec<zeno_api::Forward>, String> {
    given
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let mut forward: zeno_api::Forward = super::project::project("zeno.api.Forward", row)?;
            if forward.id.is_empty() {
                forward.id = format!("forward-{}", index + 1);
            }
            if row.get("active").is_none() {
                forward.active = true;
            }
            Ok(forward)
        })
        .collect()
}
