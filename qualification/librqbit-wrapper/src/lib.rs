//! Nexum-owned qualification wrapper over the pinned `librqbit` 9.1.0 B1 candidate.
//!
//! This crate is a qualification harness, **not** product code. It answers the two
//! questions that [`docs/RFC/0005-librqbit-qualification.md`] records as blocking B2 entry,
//! against a dependency Nexum has not accepted yet:
//!
//! 1. **Does a piece-completion storage failure reach the caller?** It does not. Upstream
//!    logs the error from `TorrentStorage::on_piece_completed` and carries on, so
//!    `wait_until_completed()` still reports success. [`gate::CompletionGate`] latches the
//!    failure and refuses completion.
//! 2. **Does stopping a session stop its workers?** It does not. `Session::stop` cancels,
//!    sleeps one second and returns without joining anything. [`owner::TransferOwner`] gives
//!    one transfer its own runtime and thread, and waits for storage quiescence before
//!    returning.
//!
//! Both barriers live here rather than upstream, which is what "Nexum-owned wrapper" means
//! in the qualification record. Nothing in this crate is wired into Nexum's product path.

pub mod fixture;
pub mod gate;
pub mod owner;
pub mod storage;

pub use gate::{CompletionGate, LatchedFailure};
pub use owner::{OwnerReport, TransferOwner, TransferStart};
pub use storage::{GuardedStorage, GuardedStorageFactory, WriteGate};
