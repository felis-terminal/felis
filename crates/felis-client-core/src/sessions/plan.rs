use felis_protocol::limits::{MAX_PASTE_BYTES, MAX_SEND_STEPS, PTY_INPUT_BUDGET};
use felis_protocol::messages::{
    InputMsg, Key, KeyEvent, KeyEventKind, KeyLocation, MouseEvent, SendStep, Validate as _,
};
use thiserror::Error;

use crate::keymap::{Chord, KeyCode};

/// How the daemon writes a send's payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadKind {
    /// Bracketed under `?2004`, as a paste from the keyboard would be.
    Paste,
    /// Written verbatim.
    Raw,
}

impl PayloadKind {
    const fn limit(self) -> usize {
        match self {
            Self::Paste => MAX_PASTE_BYTES,
            Self::Raw => PTY_INPUT_BUDGET,
        }
    }
}

/// What a step of a [`SendPlan`] came from, so a refusal can name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOrigin {
    Payload,
    /// The `n`th key or mouse argument the caller pushed, from 0.
    Arg(usize),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PlanError {
    #[error("{} is {len} bytes, past the daemon's {limit}-byte limit", match .kind {
        PayloadKind::Paste => "paste",
        PayloadKind::Raw => "raw payload",
    })]
    PayloadOverLimit {
        kind: PayloadKind,
        len: usize,
        limit: usize,
    },
    #[error("{0}")]
    Key(String),
    #[error("{steps} steps, past the daemon's {limit}-step limit")]
    TooManySteps { steps: usize, limit: usize },
}

/// The steps of one send, checked against the limits the daemon admits
/// before anything is dialed. Under `?2004` the daemon brackets a whole
/// paste, so each key or mouse argument is a step of its own: inside the
/// brackets it would be literal paste data.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendPlan {
    steps: Vec<SendStep>,
    origins: Vec<StepOrigin>,
    args: usize,
}

impl SendPlan {
    /// An empty `payload` adds no step.
    ///
    /// # Errors
    /// [`PlanError::PayloadOverLimit`].
    pub fn new(payload: Vec<u8>, kind: PayloadKind) -> Result<Self, PlanError> {
        let limit = kind.limit();
        if payload.len() > limit {
            return Err(PlanError::PayloadOverLimit {
                kind,
                len: payload.len(),
                limit,
            });
        }
        let mut plan = Self::default();
        if !payload.is_empty() {
            plan.steps.push(match kind {
                PayloadKind::Paste => SendStep::Paste(payload),
                PayloadKind::Raw => SendStep::Raw(payload),
            });
            plan.origins.push(StepOrigin::Payload);
        }
        Ok(plan)
    }

    /// Press `chord`, encoded by the daemon against the session's modes.
    ///
    /// # Errors
    /// [`PlanError::Key`] for a chord the daemon would refuse, and
    /// [`PlanError::TooManySteps`].
    pub fn key(&mut self, chord: &Chord) -> Result<(), PlanError> {
        let event = key_event(chord);
        InputMsg::Key(event.clone())
            .validate()
            .map_err(|err| PlanError::Key(err.to_string()))?;
        self.push_arg([SendStep::Key(event)])
    }

    /// One mouse argument: its events land as consecutive steps.
    ///
    /// # Errors
    /// [`PlanError::TooManySteps`].
    pub fn mouse(&mut self, events: impl IntoIterator<Item = MouseEvent>) -> Result<(), PlanError> {
        self.push_arg(events.into_iter().map(SendStep::Mouse))
    }

    /// A refused argument leaves the plan as it was.
    fn push_arg(&mut self, steps: impl IntoIterator<Item = SendStep>) -> Result<(), PlanError> {
        let steps: Vec<SendStep> = steps.into_iter().collect();
        let total = self.steps.len() + steps.len();
        if total > MAX_SEND_STEPS {
            return Err(PlanError::TooManySteps {
                steps: total,
                limit: MAX_SEND_STEPS,
            });
        }
        let arg = self.args;
        self.args += 1;
        self.origins
            .extend(std::iter::repeat_n(StepOrigin::Arg(arg), steps.len()));
        self.steps.extend(steps);
        Ok(())
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    pub(super) fn into_parts(self) -> (Vec<SendStep>, Vec<StepOrigin>) {
        (self.steps, self.origins)
    }
}

/// The wire form of `chord`, so a keystroke and a configured chord reach
/// the daemon's encoder as the same kind of fact.
#[must_use]
pub fn key_event(chord: &Chord) -> KeyEvent {
    let (key, text) = match &chord.key {
        KeyCode::Named(n) => (Key::Named(*n), None),
        KeyCode::Character(s) => {
            // The parser folds `A` to `shift+a`; a keyboard reports that
            // keystroke as `A`, and its composed text is `A`.
            let s =
                if chord.mods.shift_key() && s.len() == 1 && s.as_bytes()[0].is_ascii_lowercase() {
                    s.to_ascii_uppercase()
                } else {
                    s.clone()
                };
            // Absent under Ctrl/Alt/Super, where the encoder derives
            // control bytes and escape forms itself.
            let composed =
                (!chord.mods.control_key() && !chord.mods.alt_key() && !chord.mods.super_key())
                    .then(|| s.clone());
            (Key::Character(s), composed)
        }
    };
    KeyEvent {
        key,
        text,
        mods: chord.mods,
        kind: KeyEventKind::Press,
        // A chord names no side of the keyboard, and DECKPAM is the only
        // encoding a location changes.
        location: KeyLocation::Standard,
        unshifted: None,
        base_layout: None,
    }
}
