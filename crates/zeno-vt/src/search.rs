use std::ffi::c_void;
use std::ops::Deref;
use std::ptr::{self, from_mut, from_ref};

use crate::{Screen, Terminal, ffi};

const SUCCESS: ffi::GhosttyResult = ffi::GhosttyResult_GHOSTTY_SUCCESS;
const COMPLETE: ffi::GhosttySearchStatus = ffi::GhosttySearchStatus_GHOSTTY_SEARCH_STATUS_COMPLETE;
const RUNNING: ffi::GhosttySearchStatus = ffi::GhosttySearchStatus_GHOSTTY_SEARCH_STATUS_RUNNING;
// Bound the work of converting Ghostty's all-or-nothing match buffer under the lock.
const MAX_MATCHES: usize = 65_536;
const TOO_MANY: &str = "too many terminal search matches; use a longer search string";

#[derive(Debug)]
pub struct Matches {
    pub rows: Vec<u64>,
    pub alternate: bool,
}

struct Search<'a> {
    handle: ffi::GhosttySearch,
    free: &'a dyn Fn(ffi::GhosttySearch),
}

impl Drop for Search<'_> {
    fn drop(&mut self) {
        (self.free)(self.handle);
    }
}

/// Search the active screen and its history using the caller's terminal lock. `view` supplies
/// the terminal and its oldest retained row number.
///
/// # Safety
///
/// Every guard from `lock` must serialize access to the same terminal, which must live through
/// this call. In particular, it must not be replaced or freed while a tick uses copied data.
pub unsafe fn find<G: Deref>(
    needle: &str,
    lock: impl Fn() -> G,
    view: impl Fn(&G::Target) -> (&Terminal, u64),
) -> Result<Matches, &'static str> {
    if needle.is_empty() {
        return Err("the search text must not be empty");
    }
    let mut handle = ptr::null_mut();
    {
        let guard = lock();
        let (terminal, _) = view(&guard);
        // SAFETY: the guard serializes registration with terminal access.
        let result =
            unsafe { ffi::ghostty_search_new(ptr::null(), &raw mut handle, terminal.handle()) };
        if result != SUCCESS {
            return Err("could not allocate a terminal search");
        }
    }
    let free = |handle| {
        let _guard = lock();
        // SAFETY: the guard serializes removal of the search's tracked references.
        unsafe { ffi::ghostty_search_free(handle) };
    };
    let search = Search { handle, free: &free };
    {
        let _guard = lock();
        let needle = ffi::GhosttyString { ptr: needle.as_ptr(), len: needle.len() };
        // SAFETY: the guard serializes the update, and Ghostty copies this borrowed string.
        let result = unsafe {
            ffi::ghostty_search_set(
                handle,
                ffi::GhosttySearchOption_GHOSTTY_SEARCH_OPT_NEEDLE,
                from_ref(&needle).cast(),
            )
        };
        if result != SUCCESS {
            return Err("could not set the terminal search text");
        }
    }
    loop {
        {
            let guard = lock();
            // SAFETY: Ghostty reads the terminal only while the guard is held.
            if unsafe { ffi::ghostty_search_feed(handle) } != SUCCESS {
                return Err("could not read terminal data for the search");
            }
            // Checked as the search goes, so that one letter in a long history is refused at once
            // rather than after a scan of all of it.
            if search.count()? > MAX_MATCHES {
                return Err(TOO_MANY);
            }
            let mut status = RUNNING;
            search.get(
                ffi::GhosttySearchData_GHOSTTY_SEARCH_DATA_STATUS,
                from_mut(&mut status).cast(),
            )?;
            if status == COMPLETE {
                let (terminal, oldest) = view(&guard);
                return search.rows(terminal, oldest);
            }
        }
        let mut status = RUNNING;
        while status == RUNNING {
            // SAFETY: tick uses search-owned copies and the bound terminal is still alive.
            if unsafe { ffi::ghostty_search_tick(handle, &raw mut status) } != SUCCESS {
                return Err("could not search terminal data");
            }
        }
    }
}

impl Search<'_> {
    fn get(&self, field: ffi::GhosttySearchData, output: *mut c_void) -> Result<(), &'static str> {
        // SAFETY: each caller passes storage of the type documented for its field.
        if unsafe { ffi::ghostty_search_get(self.handle, field, output) } == SUCCESS {
            Ok(())
        } else {
            Err("could not read terminal search results")
        }
    }

    /// Matches found so far.
    fn count(&self) -> Result<usize, &'static str> {
        let mut count = 0usize;
        self.get(
            ffi::GhosttySearchData_GHOSTTY_SEARCH_DATA_TOTAL_MATCHES,
            from_mut(&mut count).cast(),
        )?;
        Ok(count)
    }

    fn rows(&self, terminal: &Terminal, oldest: u64) -> Result<Matches, &'static str> {
        let count = self.count()?;
        let mut selections = Vec::<ffi::GhosttySelection>::with_capacity(count);
        let mut buffer =
            ffi::GhosttySelectionBuffer { ptr: selections.as_mut_ptr(), cap: count, len: 0 };
        self.get(ffi::GhosttySearchData_GHOSTTY_SEARCH_DATA_MATCHES, from_mut(&mut buffer).cast())?;
        // SAFETY: a successful call filled buffer.len entries in this allocation.
        unsafe { selections.set_len(buffer.len) };
        let mut rows = Vec::with_capacity(selections.len());
        for selection in selections {
            let mut point = ffi::GhosttyPointCoordinate { x: 0, y: 0 };
            // SAFETY: feed and conversion share one lock acquisition, so the grid ref is valid.
            let result = unsafe {
                ffi::ghostty_terminal_point_from_grid_ref(
                    terminal.handle(),
                    &raw const selection.start,
                    ffi::GhosttyPointTag_GHOSTTY_POINT_TAG_SCREEN,
                    &raw mut point,
                )
            };
            if result == SUCCESS {
                rows.push(oldest + u64::from(point.y));
            }
        }
        Ok(Matches { rows, alternate: terminal.active_screen() == Screen::Alternate })
    }
}
