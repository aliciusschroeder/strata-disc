//! What a scan could not do and how long its parts took, kept with the tree
//! for the diagnostics export: why the file table was not used, the folders
//! that could not be opened, the records the MFT reader left out.

use serde::{Deserialize, Serialize};
use std::io;

/// Example paths kept per error code.
pub const EXAMPLES: usize = 3;

/// An error as the diagnostics list it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cause {
    /// The operating system's error code; None for errors Strata found itself (a damaged table).
    pub code: Option<i32>,
    pub message: String,
}

impl From<&io::Error> for Cause {
    fn from(e: &io::Error) -> Self {
        Cause { code: e.raw_os_error(), message: e.to_string() }
    }
}

/// The steps of reading a drive's file table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Opening the volume for raw reads.
    OpenVolume,
    /// The boot sector and what `$MFT` says about itself.
    ReadLayout,
    /// The records of the table.
    ReadRecords,
}

/// Why a scan that could have read the file table walked the folders instead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fallback {
    pub step: Step,
    #[serde(flatten)]
    pub cause: Cause,
}

/// Folders that could not be opened, all with the same error.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unread {
    #[serde(flatten)]
    pub cause: Cause,
    pub count: u64,
    /// Up to `EXAMPLES` of them.
    pub examples: Vec<String>,
}

impl Unread {
    /// Same error: by its code, by its text where it has none.
    pub fn same(&self, code: Option<i32>, message: impl FnOnce() -> String) -> bool {
        self.cause.code == code && (code.is_some() || self.cause.message == message())
    }
}

/// What the MFT reader could not take into the tree.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MftCounts {
    /// Records in use whose sectors do not belong together (a torn write, damage).
    pub bad_fixups: u64,
    /// Files and folders whose parent is gone; they are under `$Orphaned files`.
    pub orphans: u64,
    /// Hard-link names beyond the ones read per record.
    pub dropped_names: u64,
    /// Why the table's bitmap could not be read; every record is read then.
    pub bitmap_error: Option<Cause>,
    /// Why the table's attribute list, or a record it names, could not be
    /// read; parts of the table are missing then.
    pub attribute_list_error: Option<Cause>,
}

impl MftCounts {
    /// Adds those of another volume of the same image.
    pub fn add(&mut self, o: MftCounts) {
        self.bad_fixups += o.bad_fixups;
        self.orphans += o.orphans;
        self.dropped_names += o.dropped_names;
        self.bitmap_error = self.bitmap_error.take().or(o.bitmap_error);
        self.attribute_list_error = self.attribute_list_error.take().or(o.attribute_list_error);
    }
}

/// Milliseconds a scan spent per phase; None for one it does not have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Phases {
    /// MFT: how long each reading thread was busy, on average (reading and
    /// parsing overlap). Directory walk: the walk.
    pub read: Option<u64>,
    /// MFT: how long each parsing thread was busy, on average.
    pub parse: Option<u64>,
    /// Building the tree from what was read.
    pub assemble: Option<u64>,
}

/// All of the above for one scan.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScanDiag {
    pub fallback: Option<Fallback>,
    pub unread: Vec<Unread>,
    /// None when no MFT was read.
    pub mft: Option<MftCounts>,
    pub phases: Phases,
}
