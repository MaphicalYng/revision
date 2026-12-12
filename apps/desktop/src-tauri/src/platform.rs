//! The small platform facts the desktop shell needs to label itself.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Macos,
    Windows,
    Linux,
}

impl Platform {
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::Macos
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        {
            Self::Linux
        }
    }

    /// Value reported to the page as `window.revisionDesktop.platform`.
    pub const fn js_name(self) -> &'static str {
        match self {
            Self::Macos => "darwin",
            Self::Windows => "win32",
            Self::Linux => "linux",
        }
    }

    pub const fn is_macos(self) -> bool {
        matches!(self, Self::Macos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_names_match_the_electron_contract() {
        assert_eq!(Platform::Macos.js_name(), "darwin");
        assert_eq!(Platform::Windows.js_name(), "win32");
        assert_eq!(Platform::Linux.js_name(), "linux");
    }

    #[test]
    fn current_matches_the_target() {
        #[cfg(target_os = "macos")]
        assert_eq!(Platform::current(), Platform::Macos);
        #[cfg(target_os = "windows")]
        assert_eq!(Platform::current(), Platform::Windows);
        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        assert_eq!(Platform::current(), Platform::Linux);
    }
}
