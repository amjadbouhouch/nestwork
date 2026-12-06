//! Throwaway Nestwork homes for tests. The directory name contains a space on
//! purpose, so every test that uses it also covers paths with spaces.

use std::path::Path;

use nest_core::Paths;
use tempfile::TempDir;

/// A temp directory holding one Nestwork home (`<tmp>/nest home`, not created).
/// Deleted on drop.
pub struct TempHome {
    tmp: TempDir,
    paths: Paths,
}

impl TempHome {
    pub fn new() -> std::io::Result<Self> {
        let tmp = tempfile::Builder::new().prefix("nestwork-test").tempdir()?;
        let paths = Paths::at(tmp.path().join("nest home")).map_err(std::io::Error::other)?;
        Ok(Self { tmp, paths })
    }

    /// The temp directory that contains the home (exists).
    pub fn root(&self) -> &Path {
        self.tmp.path()
    }

    /// Paths of the home inside [`TempHome::root`]. The home dir itself is not created.
    pub fn paths(&self) -> &Paths {
        &self.paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_is_inside_root_and_not_created() {
        let h = TempHome::new().unwrap();
        assert!(h.paths().home().starts_with(h.root()));
        assert!(h.paths().home().to_string_lossy().contains(' '));
        assert!(h.root().is_dir());
        assert!(!h.paths().home().exists());
    }
}
