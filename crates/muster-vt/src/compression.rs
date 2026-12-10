//! Compressing a terminal's scrollback, and reading how much memory it holds.
//!
//! libghostty-vt compresses nothing unless asked. An embedder asks while the terminal is idle,
//! one bounded step at a time, and starts over when [`Terminal::compression_activity`] changes.
//! Only whole pages of the primary screen's history are compressed, and reading one restores
//! it.

use crate::ffi;
use crate::terminal::Terminal;

/// What one [`Terminal::compress_step`] came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionStep {
    /// More pages are left to look at: step again while the terminal stays idle.
    Pending,
    /// The pass is over. Nothing is left to do until the activity token changes.
    Complete,
    /// This platform cannot give a page's memory back while keeping its address range.
    Unsupported,
}

/// The memory one screen of a terminal holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScreenMemory {
    pub pages: u64,
    /// Physical memory behind the pages, a compressed page counting its compressed size.
    pub resident_bytes: u64,
    pub compressed_pages: u64,
    /// Kitty graphics data, which `resident_bytes` leaves out.
    pub image_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryUsage {
    pub compression_supported: bool,
    pub primary: ScreenMemory,
    /// All zero until a program first enters the alternate screen.
    pub alternate: ScreenMemory,
}

impl Terminal {
    /// A token that changes when the terminal's pages change in a way that leaves something to
    /// compress. Only equality means anything. A read that restores a compressed page does not
    /// change it.
    pub fn compression_activity(&self) -> u64 {
        let mut activity = 0u64;
        // SAFETY: the terminal is live for as long as self, and the out pointer is a local the
        // call writes a u64 to.
        unsafe { ffi::ghostty_terminal_compression_activity(self.handle(), &raw mut activity) };
        activity
    }

    /// One bounded step of compression: at most eight pages looked at and one compressed.
    pub fn compress_step(&mut self) -> CompressionStep {
        let mut result =
            ffi::GhosttyTerminalCompressionResult_GHOSTTY_TERMINAL_COMPRESSION_RESULT_UNSUPPORTED;
        // SAFETY: the terminal is live and exclusively borrowed, and the out pointer is a local
        // of the result's type.
        unsafe {
            ffi::ghostty_terminal_compress(
                self.handle(),
                ffi::GhosttyTerminalCompressionMode_GHOSTTY_TERMINAL_COMPRESSION_MODE_INCREMENTAL,
                &raw mut result,
            );
        }
        match result {
            ffi::GhosttyTerminalCompressionResult_GHOSTTY_TERMINAL_COMPRESSION_RESULT_PENDING => {
                CompressionStep::Pending
            }
            ffi::GhosttyTerminalCompressionResult_GHOSTTY_TERMINAL_COMPRESSION_RESULT_COMPLETE => {
                CompressionStep::Complete
            }
            _ => CompressionStep::Unsupported,
        }
    }

    /// How much memory the terminal holds. It restores no compressed page, but it visits every
    /// page, so it is not for reading after every write.
    pub fn memory_usage(&self) -> MemoryUsage {
        // SAFETY: the struct is plain integers and a bool, for which all zeroes is a value.
        let mut raw: ffi::GhosttyTerminalMemoryUsage = unsafe { std::mem::zeroed() };
        raw.size = size_of::<ffi::GhosttyTerminalMemoryUsage>();
        // SAFETY: the terminal is live for as long as self, and the out pointer is a struct of
        // the type the header documents for this data, with its size set.
        let result = unsafe {
            ffi::ghostty_terminal_get(
                self.handle(),
                ffi::GhosttyTerminalData_GHOSTTY_TERMINAL_DATA_MEMORY_USAGE,
                (&raw mut raw).cast(),
            )
        };
        if result != ffi::GhosttyResult_GHOSTTY_SUCCESS {
            return MemoryUsage::default();
        }
        MemoryUsage {
            compression_supported: raw.compression_supported,
            primary: ScreenMemory {
                pages: raw.primary_pages,
                resident_bytes: raw.primary_resident_bytes,
                compressed_pages: raw.primary_compressed_pages,
                image_bytes: raw.primary_image_bytes,
            },
            alternate: ScreenMemory {
                pages: raw.alternate_pages,
                resident_bytes: raw.alternate_resident_bytes,
                compressed_pages: raw.alternate_compressed_pages,
                image_bytes: raw.alternate_image_bytes,
            },
        }
    }
}
