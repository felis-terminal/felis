//! The log setup a client process runs at startup, and where its log
//! files live, so a client names them without depending on
//! `felis-transport`.

pub use felis_transport::logging::{Console, LogFile, adjacent_log_dir, init, log_dir};
