//! The message vocabulary a client sends and receives, so a client names it
//! without depending on `felis-protocol`.
//!
//! Framing, codecs, routing metadata and wire limits are left out: they
//! belong to the connection, not to the client driving it.

pub use felis_protocol::kitty_keyboard::KittyKbdFlags;
pub use felis_protocol::kitty_text_sizing::{HAlign, InvalidSizing, Sizing, VAlign};
pub use felis_protocol::messages::{
    AttachCarrier, AttachFailure, AttachRefusal, AttachTarget, Attachment, AttentionSource,
    ByteSpan, ClipboardSelection, ClipboardWrite, ColSpan, CreateFailure, CursorStyle, ExitStatus,
    FKey, GeometryAxis, GeometryRejection, GridDims, GridMsg, ImageFormat, ImageMsg, ImageTarget,
    InfoOutcome, InputMods, InputMsg, Key, KeyEvent, KeyEventKind, KeyLocation, KeyMods, Limit,
    ModifyOtherKeys, MouseAction, MouseButton, MouseEvent, MouseProtocol, NamedKey, Notification,
    NotifyToClientMsg, NotifyToDaemonMsg, ObserverKind, OmittedOutput, OpsToClientMsg,
    OpsToDaemonMsg, PaletteAction, ProgramStatusRecord, PromptJump, PromptKind, PushMsg,
    RefusalReason, RegionPosition, RegionSource, RegionToClientMsg, RegionToDaemonMsg, ReportScope,
    RequestId, RequestedDims, RequestedExtent, ResolvedId, ResourceKind, ResourceReport,
    ResourceUnit, RetargetCarrier, RetargetLanding, RetargetTarget, ScrollDirection, SearchOptions,
    SearchSource, SearchToClientMsg, SearchToDaemonMsg, SendOutcome, SendRefusal, SendStep,
    SessionField, SessionInfo, SessionNotification, SessionToClientMsg, SessionToDaemonMsg,
    SourceRect, SpawnArgs, SpawnOutcome, SshEnv, StopMode, StopOutcome, StreamErrorReason,
    StreamId, SubjectKind, SwitchDenied, SwitchScope, SwitchTarget, TerminalProgress, ThemeAction,
    ThemeChannel, UpgradeOutcome, UpgradeRefusal, Urgency, ViewportAnchor,
};
pub use felis_protocol::session_prefix::{SHORT_SESSION_PREFIX_MIN, short_session_prefix};
pub use felis_protocol::{BuildIdentity, ImageId, PlacementId, RowPayload, SessionHex};
