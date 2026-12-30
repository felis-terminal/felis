#![doc = include_str!("../README.md")]
#![cfg_attr(not(test), forbid(unsafe_code))]

pub mod a11y_text;
pub mod action;
pub mod clipboard;
#[cfg(feature = "native")]
pub mod config;
#[cfg(feature = "native")]
pub mod config_watcher;
pub mod confirm;
#[cfg(feature = "native")]
pub mod connector;
#[cfg(feature = "native")]
pub mod cursor_blink;
pub mod cursor_trail;
#[cfg(feature = "native")]
pub mod dial;
pub mod doctor;
#[cfg(feature = "native")]
pub mod env_base;
pub mod font_families;
#[cfg(feature = "native")]
pub mod frame_clocks;
pub mod grid;
pub mod hyperlink;
pub mod image_shadow;
#[cfg(feature = "json")]
pub mod json;
pub mod key_input;
pub mod keymap;
#[cfg(feature = "native")]
pub mod local_socket;
#[cfg(feature = "native")]
pub mod logging;
#[cfg(feature = "native")]
pub mod outgoing;
#[cfg(feature = "native")]
pub mod pipe;
pub mod pointer;
pub mod protocol;
pub mod pull;
pub mod redraw;
#[cfg(all(feature = "native", feature = "json"))]
pub mod relay;
pub mod renderer_effect;
#[cfg(feature = "native")]
pub mod roster;
pub mod search;
pub mod selection;
pub mod session_id;
#[cfg(feature = "native")]
pub mod sessions;
#[cfg(feature = "native")]
pub mod shader_clock;
#[cfg(feature = "native")]
pub mod shader_events;
pub mod shadow;
#[cfg(feature = "native")]
pub mod spawn;
#[cfg(feature = "native")]
mod stream;
#[cfg(test)]
mod test_support;
pub mod viewport;
pub mod window_class;

pub use action::{
    Action, ClipboardScope, Escapes, FontSizeStep, IpcAction, PipeRegionSource, PipeTarget,
    ScrollStep, SwitchDirection,
};
pub use clipboard::{Clipboard, ClipboardError, InMemoryClipboard};
#[cfg(feature = "native")]
pub use config::{
    ConfigDiagnostics, ConfigDocument, ConfigSource, Diagnostic, DiagnosticKind, EffectiveConfig,
    LoadError, Severity, config_path,
};
#[cfg(feature = "native")]
pub use connector::{
    AttachIntent, BoundedDialError, Carrier, CarrierConnection, CarrierReader, CarrierWriter,
    Closed, ConnectError, Connection, CorrelatedHandle, DEFAULT_STREAM_BUFFER, DaemonStatus, Event,
    EventReader, EventWriter, Offer, Outbox, RemoteSpawn, Reply, SendError, SessionRefusalContext,
    StreamEnd, StreamEvent, StreamItem, StreamReceiver, SwitchReply, admits,
    check_session_addressed, check_value_minor, connect, connect_carrier, dial_bounded,
    refusal_detail, ssh_command,
};
#[cfg(feature = "native")]
pub use dial::{
    DialError, DialIntent, DialedConnection, LANDING_REMOTE_SPAWN, Landing, LaunchCwdError,
    RECONNECT_ATTEMPT_TIMEOUT, ROSTER_FETCH_TIMEOUT, ReconnectError, Reconnector, Redial,
    fetch_roster, launch_args, reconnector_for_target, spawn_args_from_cli,
};
pub use felis_protocol::{ImageId, PlacementId};
pub use hyperlink::{ActivationRejection, ActivationTarget, SchemeClass};
pub use image_shadow::{
    ClientImage, ClientPlacement, ImageDraw, ImageLayout, ImageShadow, ImageShadowError,
    VirtualPlacement,
};
pub use keymap::{BindingValue, Chord, FKey, KeyCode, Keymap, Modifiers, NamedKey, PipeSink};
#[cfg(feature = "native")]
pub use outgoing::{
    CoalesceKey, OutgoingFrame, OutgoingFull, OutgoingQueue, coalesce_key, seals_key,
};
pub use selection::{GridPos, Selection, SelectionMode};
pub use shadow::{ShadowError, ShadowScreen};
#[cfg(feature = "native")]
pub use spawn::{DaemonCommand, SpawnConnectError, connect_or_spawn_daemon, installed_daemon};
#[cfg(feature = "native")]
pub use stream::OpenFrom;
