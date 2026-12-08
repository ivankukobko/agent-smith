//! Per-OS sandbox backends (Phase 3): Landlock + seccomp on Linux, Seatbelt on macOS, Job objects (later
//! AppContainer) on Windows, and a container backend everywhere.

/// Which isolation is actually available on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    LinuxLandlock,
    MacosSeatbelt,
    WindowsJobObject,
    Container,
    /// No isolation: every command must be approved.
    None,
}
