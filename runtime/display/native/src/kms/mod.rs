//! Host virtual DRM/KMS display server (`<dir>/kms`), evdev input hub (`<dir>/input`),
//! and guest agent bridge (`<dir>/s/agent`).

pub mod agent;
pub mod fence;
pub mod input;
pub mod protocol;
mod seqpacket;
pub mod server;
mod state;

#[cfg(test)]
mod tests;

pub use agent::AgentBridge;
pub use input::{
    INPUT_DEV_ABS_MOUSE, INPUT_DEV_GEOMETRY, INPUT_DEV_IME_COMMIT, INPUT_DEV_KEYBOARD,
    INPUT_DEV_REL_MOUSE, INPUT_DEV_TOUCH, ImeCommitFn, InputHub,
};
pub use server::{KmsDisplayConfig, KmsEvents, KmsReceivers, KmsSenders, KmsServer};
