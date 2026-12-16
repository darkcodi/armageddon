//! Spike S2's parts that need no window: the terminal session, the input encodings, the
//! colours and the frame meter. The window is in `main.rs` and `view.rs`.

pub mod frames;
pub mod input;
pub mod term;
pub mod theme;
