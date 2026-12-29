//! Host virtual DRM/KMS display server (`<dir>/kms`), evdev input hub (`<dir>/input`),
//! and guest agent bridge (`<dir>/s/agent`).

pub mod agent;
mod ahb;
mod fb;
pub mod fence;
pub mod input;
pub mod protocol;
pub mod server;
mod state;

#[cfg(test)]
mod agent_input_tests;
#[cfg(test)]
mod ahb_tests;
#[cfg(test)]
mod dirty_fb_tests;
#[cfg(test)]
mod orientation_tests;
#[cfg(test)]
mod tests;

pub use agent::AgentBridge;
pub use input::{
    INPUT_DEV_ABS_MOUSE, INPUT_DEV_GEOMETRY, INPUT_DEV_GRAPHICS_TABLET, INPUT_DEV_IME_COMMIT,
    INPUT_DEV_KEYBOARD, INPUT_DEV_REL_MOUSE, INPUT_DEV_STYLUS, INPUT_DEV_TOUCH, INPUT_DEV_TOUCHPAD,
    INPUT_NUM_DEVICES, ImeCommitFn, InputActivityFn, InputHub,
};
pub use server::{KmsDisplayConfig, KmsEvents, KmsReceivers, KmsSenders, KmsServer};
