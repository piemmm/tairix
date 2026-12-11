//! `smbd`'s roles run on the kernel: the front, or the child role it
//! re-entered this binary as.

mod front;
mod fs;
mod roles;

/// Serve as the role this process was started in; its exit status.
#[must_use]
pub fn main() -> i32 {
    if tairix_sandbox::rt::session_worker_role() {
        return roles::protocol();
    }
    match tairix_rt::arg(1) {
        Some(role) if role == roles::FILES_ROLE => roles::files(),
        Some(role) if role == crate::opener::ROLE => roles::opener(),
        _ => front::front(),
    }
}
