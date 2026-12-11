//! File modes a write applies to what it creates (`imports.handoff_permissions` and
//! `imports.umask`). They live with the settings that produce them; `confined`'s writer and
//! the library's pointer rewrites take them from here.

use nix::libc::mode_t;
use nix::sys::stat::Mode;

/// The mode a written file asks for, before the process umask and any chmod.
pub const FILE_MODE: mode_t = 0o666;
/// The mode a folder made for a written file asks for.
pub const DIR_MODE: mode_t = 0o777;

/// What a write chmods what it creates to: 1.x let the process umask decide, which is
/// what an unconfigured [`Modes`] still does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    /// One exact mode for the file and every folder made for it.
    exact: Option<Mode>,
    /// Permission bits removed from the `0666` file and `0777` folder modes.
    mask: Option<Mode>,
}

impl Modes {
    /// The file and every folder made for it are chmodded to exactly `mode`.
    #[must_use]
    pub const fn exact(mode: Mode) -> Self {
        Self {
            exact: Some(mode),
            mask: None,
        }
    }

    /// `mask` is removed from the `0666` file and `0777` folder modes, whatever the process
    /// umask leaves.
    #[must_use]
    pub const fn masked_by(mask: Mode) -> Self {
        Self {
            exact: None,
            mask: Some(mask),
        }
    }

    /// The mode to chmod a written file to; `None` keeps what the process umask left.
    #[must_use]
    pub fn file(self) -> Option<Mode> {
        self.exact
            .or_else(|| self.mask.map(|mask| without(FILE_MODE, mask)))
    }

    /// The mode to chmod a folder made for a written file to.
    #[must_use]
    pub fn dir(self) -> Option<Mode> {
        self.exact
            .or_else(|| self.mask.map(|mask| without(DIR_MODE, mask)))
    }
}

/// `mode` without the permission bits `mask` holds.
pub fn without(mode: mode_t, mask: Mode) -> Mode {
    Mode::from_bits_truncate(mode & !mask.bits())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_without_a_setting_keep_what_the_process_umask_leaves() {
        assert_eq!(Modes::default().file(), None);
        assert_eq!(Modes::default().dir(), None);
        let umask = Mode::from_bits_truncate(0o002);
        assert_eq!(
            Modes::masked_by(umask).file(),
            Some(Mode::from_bits_truncate(0o664))
        );
        assert_eq!(
            Modes::masked_by(umask).dir(),
            Some(Mode::from_bits_truncate(0o775))
        );
        assert_eq!(Modes::exact(umask).file(), Some(umask));
        assert_eq!(Modes::exact(umask).dir(), Some(umask));
    }
}
