use std::{path::PathBuf, sync::Arc};

use openmix_core::preflight::{Assessment, MediaTarget, RelinkError};

#[derive(Debug, Clone, Default)]
pub struct PreflightView {
    pub assessment: Assessment,
    pub generation: u64,
    pub media: Arc<[MediaIssue]>,
}

#[derive(Debug, Clone)]
pub struct MediaIssue {
    pub check_index: usize,
    pub target: MediaTarget,
    pub path: PathBuf,
    pub directory: bool,
}

#[derive(Debug, Clone)]
pub struct RelinkMatch {
    pub target: MediaTarget,
    pub original: PathBuf,
    pub candidates: Arc<[PathBuf]>,
}

#[derive(Debug, Clone, Default)]
pub enum RelinkUpdate {
    #[default]
    Idle,
    Pending,
    Preview {
        generation: u64,
        matches: Arc<[RelinkMatch]>,
    },
    Applied,
    Failed(RelinkError),
}

#[derive(Debug)]
pub struct RelinkSelection {
    pub generation: u64,
    pub replacements: Vec<(MediaTarget, PathBuf)>,
}
