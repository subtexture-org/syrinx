//! The one place that decides whether a caller may read an agent's store.
//!
//! Today it allows everything: no daemon in the stack checks who is calling,
//! and that is accepted for now. When the stack is hardened, the check goes
//! in `allow`, and nothing else in Syrinx or in any engine has to change.
//! Every read Syrinx makes of an agent's store passes through `allow` first
//! (see `ask` in serve.rs, the only caller of `Engines::sparql`).

use crate::directory::Agent;
use crate::engines::Engine;

/// Who is asking. Empty until there is something to verify a caller with.
#[derive(Clone, Debug, Default)]
pub struct Caller {}

pub fn allow(_caller: &Caller, _agent: &Agent, _engine: Engine) -> Result<(), String> {
    Ok(())
}
