//! Client-side mirror of Kitty graphics state driven by `ImageMsg`.
//!
//! Placements preserve insertion order, which the layout keeps on equal z.

use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};

use felis_grid::{ScreenBuffer, image_layout::LayoutImages};
use felis_protocol::{
    ImageId, PlacementId,
    messages::{
        ImageFormat, ImageMsg, ImageTarget, MAX_IMAGE_BYTES, MAX_IMAGE_FRAMES,
        MAX_SESSION_IMAGE_BYTES, SourceRect,
    },
};
use thiserror::Error;
// The renderer sits below client-core in the dependency order, so it
// cannot name a type defined here.
pub use felis_grid::image_layout::{ImageDraw, ImageLayout};
pub use felis_grid::images::{ClientPlacement, VirtualPlacement};

/// Process-wide rather than per shadow: a session switch replaces the
/// shadow, and a conversion still in flight from the replaced shadow
/// must not match a token its successor hands out.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_generation() -> u64 {
    NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)
}

/// Two images' worth of the daemon's 16 rectangles per frame and
/// fan-out, so a redraw that misses no fan-out can always patch.
const EDIT_RING: usize = 32;

/// One region patch to an image's displayed frame, which moved it from
/// generation `from` to `to`.
#[derive(Debug, Clone, Copy)]
struct Edit {
    id: ImageId,
    from: u64,
    to: u64,
    rect: SourceRect,
}

/// The latest patches across every image, oldest overwritten first.
/// Fixed-size and shared rather than per image: a per-image log would
/// grow [`ClientImage`], and with it the charge per entry, past what
/// the daemon's store charges for the same image, so the mirror could
/// refuse a session the store admitted.
#[derive(Debug)]
struct EditRing {
    edits: [Option<Edit>; EDIT_RING],
    next: usize,
}

impl Default for EditRing {
    fn default() -> Self {
        Self {
            edits: [None; EDIT_RING],
            next: 0,
        }
    }
}

impl EditRing {
    const fn push(&mut self, edit: Edit) {
        self.edits[self.next] = Some(edit);
        self.next = (self.next + 1) % EDIT_RING;
    }

    fn oldest_first(&self) -> impl Iterator<Item = &Edit> {
        let (newer, older) = self.edits.split_at(self.next);
        older.iter().chain(newer).flatten()
    }

    /// Appends to `out` the chain of `id`'s patches that leads from
    /// `since` to `current`; `false`, leaving `out` as it was, when the
    /// ring does not hold every link.
    fn chain(&self, id: ImageId, since: u64, current: u64, out: &mut Vec<SourceRect>) -> bool {
        let start = out.len();
        let mut at = since;
        for edit in self.oldest_first().filter(|e| e.id == id) {
            if at == current {
                break;
            }
            if edit.from == at {
                out.push(edit.rect);
                at = edit.to;
            }
        }
        if at != current {
            out.truncate(start);
        }
        at == current
    }
}

/// One animation frame. felis ships coalesced frames
/// (docs/reference/protocols/kitty-graphics.md "Animation"), so each
/// frame is a complete pixel buffer.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ClientFrame {
    /// Empty until `complete`: bytes still in transfer are not here.
    pub pixels: Vec<u8>,
    pub complete: bool,
}

/// `frames[0]` is the root image (Kitty frame number 1); animation
/// frames arrive over the same `Header`/`Chunk`/`Complete` triple under
/// [`ImageTarget::Frame`]. The daemon drives playback and names the
/// displayed frame with `ShowFrame`; the client never animates on its
/// own (docs/reference/protocols/kitty-graphics.md "Animation").
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ClientImage {
    /// Image width in pixels (Kitty `s=`).
    pub width: u32,
    /// Image height in pixels (Kitty `v=`).
    pub height: u32,
    /// Post-decode format: the daemon decodes `f=100`/PNG, so it arrives
    /// as [`ImageFormat::Rgba32`].
    pub format: ImageFormat,
    /// Byte length of every frame buffer of this image:
    /// `width × height × bytes_per_pixel`. Frames inherit the geometry.
    pub frame_len: usize,
    /// Playback order; `frames[0]` is the root. Always non-empty.
    pub frames: Vec<ClientFrame>,
    pub current: usize,
    /// The displayed frame has completed since the entry was opened. A
    /// re-transmission of that frame keeps it drawable on the copy the
    /// frontend already holds; a whole-image replacement does not, as
    /// kitty frees an image's pixels when a transmission under its id
    /// starts.
    drawable: bool,
    generation: u64,
    /// [`LayoutImages::stack_rank`]: the daemon's creation serial, or
    /// first arrival from a daemon that sends none.
    rank: u64,
}

impl ClientImage {
    /// Empty while the displayed frame's bytes are still arriving.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.frames[self.current].pixels
    }

    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.frames[self.current].complete
    }

    #[must_use]
    pub const fn current_frame(&self) -> usize {
        self.current
    }

    #[must_use]
    pub const fn frame_count(&self) -> usize {
        self.frames.len()
    }

    #[must_use]
    pub const fn is_drawable(&self) -> bool {
        self.drawable
    }

    /// Changes whenever what this image displays changes, and is never
    /// reused within the process: an asynchronous frontend tags a pixel
    /// conversion with it and installs the result only if it still
    /// matches.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The displayed frame as straight RGBA8, the one format a canvas
    /// `ImageData` takes.
    pub fn write_rgba8(&self, out: &mut Vec<u8>) {
        out.clear();
        match self.format {
            ImageFormat::Rgba32 => out.extend_from_slice(self.pixels()),
            ImageFormat::Rgb24 => {
                out.reserve(self.pixels().len() / 3 * 4);
                for px in self.pixels().as_chunks::<3>().0 {
                    out.extend_from_slice(&[px[0], px[1], px[2], 0xFF]);
                }
            }
        }
    }
}

/// A transfer the mirror will not honor. Every variant is raised
/// *before* the message is acted on, so the shadow the connection dies
/// holding is the one it held before the frame arrived.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ImageShadowError {
    /// One image claimed more than [`MAX_IMAGE_BYTES`].
    #[error("image {id} claimed {claimed} bytes, over the {MAX_IMAGE_BYTES}-byte per-image cap")]
    ImageBytes { id: u32, claimed: u64 },
    /// The claim would carry the whole mirror past
    /// [`MAX_SESSION_IMAGE_BYTES`].
    #[error(
        "image {id} would retain {wanted} bytes, over the {MAX_SESSION_IMAGE_BYTES}-byte session cap"
    )]
    SessionBytes { id: u32, wanted: usize },
    #[error("image {id} named frame {number}, past the {MAX_IMAGE_FRAMES}-frame cap")]
    FrameIndex { id: u32, number: u32 },
    /// One transfer at a time is the ordering contract: two open would
    /// put the arriving chunks' destination in question.
    #[error("image {id} opened a transfer while image {open}'s was still open")]
    HeaderWhileActive { id: u32, open: u32 },
    /// A frame inherits its geometry, so an unheld id leaves nothing to
    /// inherit.
    #[error("frame header named image {id}, which the mirror does not hold")]
    FrameForUnknownImage { id: u32 },
    /// Appending is `have + 1`; anything further would leave the frames
    /// between undefined.
    #[error("image {id} named frame {number} with only {have} frames transferred")]
    FrameNumberSkipsAhead { id: u32, number: u32, have: usize },
    /// A region patches bytes the mirror holds, so a frame it has not
    /// completed leaves nothing to patch.
    #[error("image {id} named a region of frame {number} with {have} frames held")]
    RegionForUnheldFrame { id: u32, number: u32, have: usize },
    #[error("image {id} named a region outside its {width}x{height} geometry")]
    RegionOutOfBounds { id: u32, width: u32, height: u32 },
    #[error("image {id} sent pixel bytes with no transfer open")]
    ChunkWithoutHeader { id: u32 },
    #[error("image {id} completed a transfer that was never opened")]
    CompleteWithoutHeader { id: u32 },
    #[error("image {named} spoke for image {open}'s open transfer")]
    TransferIdMismatch { open: u32, named: u32 },
    #[error("image {id} sent {received} bytes into a {expected}-byte frame")]
    ChunkOverrun {
        id: u32,
        expected: usize,
        received: usize,
    },
    /// Accepting a short completion would paint the shortfall as
    /// transparent pixels the producer never sent.
    #[error("image {id} completed with {received} of {expected} bytes")]
    IncompleteComplete {
        id: u32,
        expected: usize,
        received: usize,
    },
}

/// The one transfer a connection may have open. `slot` indexes the
/// image's `frames` and stays valid until the transfer closes: the
/// only removal ([`ImageMsg::Delete`]) aborts the transfer with it.
#[derive(Debug)]
struct ActiveTransfer {
    id: ImageId,
    slot: usize,
    expected: usize,
    /// Moved into the frame only at `Complete`, so neither a reused
    /// buffer's old image nor a half-written one is reachable, and a
    /// re-sent displayed frame keeps what was on screen. Uncharged for
    /// that re-send: the daemon admits an in-place edit at the cap.
    /// Holds exactly the bytes received so far.
    pixels: Vec<u8>,
    /// Set for a region transfer: `pixels` holds the rectangle alone,
    /// written over the frame at `Complete`.
    region: Option<SourceRect>,
}

/// What one mirrored image costs the aggregate before a single pixel:
/// the entry and the key that finds it.
const ENTRY_OVERHEAD: usize = size_of::<ClientImage>() + size_of::<ImageId>();

/// What one frame slot costs whether or not pixels ever arrive for it.
const FRAME_OVERHEAD: usize = size_of::<ClientFrame>();

/// Direct placements in arrival order. A removal leaves a hole rather
/// than shifting the tail, so one message costs the same however many
/// placements are held; the holes are swept once they outnumber the
/// live entries.
#[derive(Debug, Default)]
struct DirectPlacements {
    slots: Vec<Option<ClientPlacement>>,
    index: HashMap<(ImageId, Option<PlacementId>), usize>,
}

impl DirectPlacements {
    fn iter(&self) -> impl Iterator<Item = &ClientPlacement> + Clone {
        self.slots.iter().flatten()
    }

    fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    fn upsert(&mut self, placement: ClientPlacement) {
        match self
            .index
            .entry((placement.image_id, placement.placement_id))
        {
            Entry::Occupied(at) => self.slots[*at.get()] = Some(placement),
            Entry::Vacant(at) => {
                at.insert(self.slots.len());
                self.slots.push(Some(placement));
            }
        }
    }

    fn remove(&mut self, key: (ImageId, Option<PlacementId>)) {
        if let Some(at) = self.index.remove(&key) {
            self.slots[at] = None;
            self.sweep();
        }
    }

    fn remove_image(&mut self, id: ImageId) {
        let slots = &mut self.slots;
        self.index.retain(|&(image, _), &mut at| {
            let keep = image != id;
            if !keep {
                slots[at] = None;
            }
            keep
        });
        self.sweep();
    }

    fn iter_mut(&mut self) -> impl Iterator<Item = &mut ClientPlacement> {
        self.slots.iter_mut().flatten()
    }

    fn sweep(&mut self) {
        if self.slots.len() <= 2 * self.index.len() {
            return;
        }
        self.slots.retain(Option::is_some);
        for (i, p) in self.slots.iter().flatten().enumerate() {
            if let Some(at) = self.index.get_mut(&(p.image_id, p.placement_id)) {
                *at = i;
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct ImageShadow {
    images: HashMap<ImageId, ClientImage>,
    image_order: Vec<ImageId>,
    placements: DirectPlacements,
    virtual_placements: Vec<VirtualPlacement>,
    dirty_images: HashSet<ImageId>,
    edits: EditRing,
    /// Bytes the images above hold ([`ImageShadow::bytes_of`]'s unit),
    /// kept as a running total: the aggregate has to be answerable
    /// before a header is applied, and re-summing every frame of every
    /// image per header is the one cost the mirror pays per
    /// multi-megabyte transmission.
    retained: usize,
    active: Option<ActiveTransfer>,
    /// The last pixel buffer a frame gave up, reused by the next one of
    /// the same length so a stream of same-sized frames does not
    /// allocate. Uncharged and never readable from
    /// outside: it is one frame at most, and a mismatched request drops
    /// it.
    spare: Vec<u8>,
    /// Images first heard of, for [`ClientImage::rank`] when the daemon
    /// sends no serial.
    arrivals: u64,
}

impl ImageShadow {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn images(&self) -> &HashMap<ImageId, ClientImage> {
        &self.images
    }

    #[must_use]
    pub fn image(&self, id: ImageId) -> Option<&ClientImage> {
        self.images.get(&id)
    }

    /// Insertion order, which [`ImageLayout`] keeps among equal-z
    /// placements of an image only when the daemon sends no serial.
    pub fn placements(&self) -> impl Iterator<Item = &ClientPlacement> + Clone {
        self.placements.iter()
    }

    /// What the layout resolves a `U+10EEEE` cell against.
    #[must_use]
    pub fn virtual_placements(&self) -> &[VirtualPlacement] {
        &self.virtual_placements
    }

    /// Bytes the mirror holds (pixels plus the entry and frame records
    /// that carry them), checked against [`MAX_SESSION_IMAGE_BYTES`].
    #[must_use]
    pub const fn retained_bytes(&self) -> usize {
        self.retained
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.images.is_empty() && self.placements.is_empty() && self.virtual_placements.is_empty()
    }

    /// Lays out this shadow's placements over `screen`, the composed
    /// viewport the client paints; see [`ImageLayout::rebuild`].
    pub fn layout_into(
        &self,
        layout: &mut ImageLayout,
        screen: &ScreenBuffer,
        cell_px: (f32, f32),
        viewport: u32,
    ) {
        layout.rebuild(
            screen,
            self,
            self.placements.iter(),
            &self.virtual_placements,
            cell_px,
            viewport,
        );
    }

    /// In image insertion order: the renderer's atlas-allocation cache
    /// relies on a stable order, and `HashSet` iteration would shuffle.
    pub fn take_dirty_images(&mut self) -> Vec<ImageId> {
        if self.dirty_images.is_empty() {
            return Vec::new();
        }
        let drained = self
            .image_order
            .iter()
            .filter(|id| self.dirty_images.contains(*id))
            .copied()
            .collect();
        self.dirty_images.clear();
        drained
    }

    /// Appends to `out` every rectangle `id`'s displayed pixels changed
    /// in since its generation was `since`, or returns `false` when the
    /// change since then is not a run of patches the ring still holds.
    pub fn edits_since(&self, id: ImageId, since: u64, out: &mut Vec<SourceRect>) -> bool {
        self.images
            .get(&id)
            .is_some_and(|image| self.edits.chain(id, since, image.generation, out))
    }

    /// Applies an image message to update the mirror.
    ///
    /// # Errors
    /// [`ImageShadowError`] on protocol memory-cap violations or invalid state
    /// transitions, indicating peer corruption.
    pub fn apply(&mut self, msg: &ImageMsg) -> Result<(), ImageShadowError> {
        match msg {
            ImageMsg::Header { id, target } => return self.apply_header(*id, *target),
            ImageMsg::Chunk { id, bytes } => return self.apply_chunk(*id, bytes),
            ImageMsg::Complete { id } => return self.apply_complete(*id),
            ImageMsg::Delete { id } => {
                self.apply_delete(*id);
            }
            ImageMsg::Placement {
                image_id,
                placement_id,
                anchor_row,
                anchor_col,
                cols,
                rows,
                source,
                z_index,
                requested,
                serial,
            } => {
                self.apply_placement(ClientPlacement {
                    image_id: *image_id,
                    placement_id: *placement_id,
                    anchor_row: *anchor_row,
                    anchor_col: *anchor_col,
                    cols: *cols,
                    rows: *rows,
                    source: *source,
                    z_index: *z_index,
                    requested: *requested,
                    serial: *serial,
                });
            }
            ImageMsg::PlacementRemoved {
                image_id,
                placement_id,
            } => {
                self.apply_placement_removed(*image_id, *placement_id);
            }
            ImageMsg::VirtualPlacement {
                image_id,
                placement_id,
                cols,
                rows,
                z_index,
            } => {
                self.apply_virtual_placement(VirtualPlacement {
                    image_id: *image_id,
                    placement_id: *placement_id,
                    anonymous: false,
                    cols: *cols,
                    rows: *rows,
                    z_index: *z_index,
                    serial: 0,
                });
            }
            ImageMsg::ShowFrame { id, number } => {
                self.apply_show_frame(*id, *number);
            }
            ImageMsg::PlacementsShifted { lines } => {
                self.apply_placements_shifted(*lines);
            }
        }
        Ok(())
    }

    /// Bytes one entry holds: pixels plus the records carrying them, matching
    /// [`felis_grid::images::ImageEntry::byte_len`]. Counting pixels alone
    /// would allow frame-record amplification
    /// (`docs/explanation/protocols/kitty-graphics.md`). A frame counts
    /// at its claimed length from the header on.
    const fn bytes_of(entry: &ClientImage) -> usize {
        ENTRY_OVERHEAD + entry.frames.len() * (FRAME_OVERHEAD + entry.frame_len)
    }

    /// Computed at wire width and saturating, so two `u32::MAX` axes
    /// refuse rather than wrap into a plausible length.
    fn frame_len(
        id: ImageId,
        width: u32,
        height: u32,
        format: ImageFormat,
    ) -> Result<usize, ImageShadowError> {
        let claimed = u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(format.bytes_per_pixel() as u64);
        let over = ImageShadowError::ImageBytes { id: id.0, claimed };
        if claimed > MAX_IMAGE_BYTES {
            return Err(over);
        }
        usize::try_from(claimed).map_err(|_| over)
    }

    /// The aggregate after `id`'s claim replaces `freed` bytes of what
    /// it already holds, or the typed refusal.
    const fn admit_aggregate(
        &self,
        id: ImageId,
        freed: usize,
        claimed: usize,
    ) -> Result<usize, ImageShadowError> {
        let wanted = self.retained - freed + claimed;
        if wanted > MAX_SESSION_IMAGE_BYTES {
            return Err(ImageShadowError::SessionBytes { id: id.0, wanted });
        }
        Ok(wanted)
    }

    /// An empty buffer with room for `len` bytes.
    fn frame_buffer(&mut self, len: usize) -> Vec<u8> {
        let mut spare = std::mem::take(&mut self.spare);
        if spare.len() == len {
            spare.clear();
            spare
        } else {
            Vec::with_capacity(len)
        }
    }

    /// An empty buffer (a frame whose bytes never arrived) would only
    /// displace a usable spare.
    fn recycle(&mut self, pixels: Vec<u8>) {
        if !pixels.is_empty() {
            self.spare = pixels;
        }
    }

    /// Mirror-only: anchors past the daemon's retention horizon arrive
    /// as explicit `PlacementRemoved`s, so this never drops an entry no
    /// matter how negative its row goes.
    fn apply_placements_shifted(&mut self, lines: u32) {
        let lines = i32::try_from(lines).unwrap_or(i32::MAX);
        for p in self.placements.iter_mut() {
            p.anchor_row = p.anchor_row.saturating_sub(lines);
        }
    }

    fn apply_header(&mut self, id: ImageId, target: ImageTarget) -> Result<(), ImageShadowError> {
        if let Some(open) = &self.active {
            return Err(ImageShadowError::HeaderWhileActive {
                id: id.0,
                open: open.id.0,
            });
        }
        let slot = match target {
            ImageTarget::New {
                width,
                height,
                format,
                serial,
            } => self.open_new(id, width, height, format, serial)?,
            ImageTarget::Frame { number } => self.open_frame(id, number)?,
            ImageTarget::Region { number, rect } => {
                let (slot, expected) = self.open_region(id, number, rect)?;
                self.active = Some(ActiveTransfer {
                    id,
                    slot,
                    expected,
                    pixels: Vec::with_capacity(expected),
                    region: Some(rect),
                });
                return Ok(());
            }
        };
        let expected = self.images.get(&id).map_or(0, |entry| entry.frame_len);
        let pixels = self.frame_buffer(expected);
        self.active = Some(ActiveTransfer {
            id,
            slot,
            expected,
            pixels,
            region: None,
        });
        Ok(())
    }

    /// Refused rather than skipped: the daemon ships a region only for
    /// a frame this connection already received whole, so one the
    /// mirror lacks is a broken stream, and the reconnect that follows
    /// the refusal rehydrates every frame whole. Uncharged, as a patch
    /// changes no frame's length.
    fn open_region(
        &self,
        id: ImageId,
        number: NonZeroU32,
        rect: SourceRect,
    ) -> Result<(usize, usize), ImageShadowError> {
        let entry = self
            .images
            .get(&id)
            .ok_or(ImageShadowError::FrameForUnknownImage { id: id.0 })?;
        let slot = number.get() as usize - 1;
        if !entry.frames.get(slot).is_some_and(|f| f.complete) {
            return Err(ImageShadowError::RegionForUnheldFrame {
                id: id.0,
                number: number.get(),
                have: entry.frames.len(),
            });
        }
        let fits = |at: u32, len: u32, axis: u32| u64::from(at) + u64::from(len) <= u64::from(axis);
        if !fits(rect.x, rect.width, entry.width) || !fits(rect.y, rect.height, entry.height) {
            return Err(ImageShadowError::RegionOutOfBounds {
                id: id.0,
                width: entry.width,
                height: entry.height,
            });
        }
        let bpp = entry.format.bytes_per_pixel();
        Ok((slot, rect.width as usize * rect.height as usize * bpp))
    }

    /// Replaces the whole entry, animation frames included: a fresh
    /// transmission under a live id is a new image, not an edit, though
    /// it keeps its rank as kitty keeps the image's id.
    fn open_new(
        &mut self,
        id: ImageId,
        width: u32,
        height: u32,
        format: ImageFormat,
        serial: Option<u64>,
    ) -> Result<usize, ImageShadowError> {
        let frame_len = Self::frame_len(id, width, height, format)?;
        let freed = self.images.get(&id).map_or(0, Self::bytes_of);
        let retained =
            self.admit_aggregate(id, freed, ENTRY_OVERHEAD + FRAME_OVERHEAD + frame_len)?;
        let rank = match (serial, self.images.get(&id)) {
            (Some(serial), _) => serial,
            (None, Some(held)) => held.rank,
            (None, None) => {
                self.arrivals += 1;
                self.arrivals
            }
        };
        if let Some(held) = self.images.get_mut(&id)
            && let Some(root) = held.frames.first_mut()
        {
            let pixels = std::mem::take(&mut root.pixels);
            self.recycle(pixels);
        }
        let entry = ClientImage {
            width,
            height,
            format,
            frame_len,
            frames: vec![ClientFrame {
                pixels: Vec::new(),
                complete: false,
            }],
            current: 0,
            drawable: false,
            generation: next_generation(),
            rank,
        };
        let is_new = !self.images.contains_key(&id);
        self.images.insert(id, entry);
        if is_new {
            self.image_order.push(id);
        }
        // Un-dirty until the next Complete; otherwise an in-flight
        // replacement trips the renderer's "is this image new" check on
        // a half-filled buffer.
        self.dirty_images.remove(&id);
        self.retained = retained;
        Ok(0)
    }

    /// `number` is 1-based: `1` re-transmits the root in place, `have +
    /// 1` appends. Anything further ahead is refused rather than
    /// gap-filled, because the frames between would be buffers no
    /// producer ever described.
    fn open_frame(&mut self, id: ImageId, number: NonZeroU32) -> Result<usize, ImageShadowError> {
        // Judged before the lookup, so a hostile number's answer does
        // not depend on what the mirror happens to hold.
        let slot = usize::try_from(number.get() - 1)
            .ok()
            .filter(|_| number.get() as usize <= MAX_IMAGE_FRAMES)
            .ok_or_else(|| ImageShadowError::FrameIndex {
                id: id.0,
                number: number.get(),
            })?;
        let entry = self
            .images
            .get(&id)
            .ok_or(ImageShadowError::FrameForUnknownImage { id: id.0 })?;
        let have = entry.frames.len();
        if slot > have {
            return Err(ImageShadowError::FrameNumberSkipsAhead {
                id: id.0,
                number: number.get(),
                have,
            });
        }
        let frame_len = entry.frame_len;
        if entry.drawable && entry.current == slot {
            return Ok(slot);
        }
        let freed = if slot < have {
            FRAME_OVERHEAD + frame_len
        } else {
            0
        };
        let retained = self.admit_aggregate(id, freed, FRAME_OVERHEAD + frame_len)?;

        let frame = ClientFrame {
            pixels: Vec::new(),
            complete: false,
        };
        let mut replaced = Vec::new();
        if let Some(entry) = self.images.get_mut(&id) {
            if slot < entry.frames.len() {
                replaced = std::mem::replace(&mut entry.frames[slot], frame).pixels;
            } else {
                entry.frames.push(frame);
            }
            self.retained = retained;
        }
        self.recycle(replaced);
        Ok(slot)
    }

    fn apply_chunk(&mut self, id: ImageId, bytes: &[u8]) -> Result<(), ImageShadowError> {
        let active = self
            .active
            .as_ref()
            .ok_or(ImageShadowError::ChunkWithoutHeader { id: id.0 })?;
        if active.id != id {
            return Err(ImageShadowError::TransferIdMismatch {
                open: active.id.0,
                named: id.0,
            });
        }
        let end = active.pixels.len() + bytes.len();
        if end > active.expected {
            return Err(ImageShadowError::ChunkOverrun {
                id: id.0,
                expected: active.expected,
                received: end,
            });
        }
        if let Some(active) = self.active.as_mut() {
            active.pixels.extend_from_slice(bytes);
        }
        Ok(())
    }

    fn apply_complete(&mut self, id: ImageId) -> Result<(), ImageShadowError> {
        let active = self
            .active
            .as_ref()
            .ok_or(ImageShadowError::CompleteWithoutHeader { id: id.0 })?;
        if active.id != id {
            return Err(ImageShadowError::TransferIdMismatch {
                open: active.id.0,
                named: id.0,
            });
        }
        if active.pixels.len() != active.expected {
            return Err(ImageShadowError::IncompleteComplete {
                id: id.0,
                expected: active.expected,
                received: active.pixels.len(),
            });
        }
        let slot = active.slot;
        let Some(ActiveTransfer {
            mut pixels, region, ..
        }) = self.active.take()
        else {
            return Ok(());
        };
        if let Some(rect) = region {
            self.patch_region(id, slot, rect, &pixels);
            return Ok(());
        }
        if let Some(entry) = self.images.get_mut(&id) {
            if let Some(frame) = entry.frames.get_mut(slot) {
                std::mem::swap(&mut frame.pixels, &mut pixels);
                frame.complete = true;
            }
            if entry.current == slot {
                entry.drawable = true;
                entry.generation = next_generation();
                self.dirty_images.insert(id);
            }
        }
        self.recycle(pixels);
        Ok(())
    }

    fn patch_region(&mut self, id: ImageId, slot: usize, rect: SourceRect, rows: &[u8]) {
        let Some(entry) = self.images.get_mut(&id) else {
            return;
        };
        let bpp = entry.format.bytes_per_pixel();
        let (stride, row) = (entry.width as usize * bpp, rect.width as usize * bpp);
        let Some(frame) = entry.frames.get_mut(slot) else {
            return;
        };
        if row == 0 {
            return;
        }
        for (r, src) in rows.chunks_exact(row).enumerate() {
            let at = (rect.y as usize + r) * stride + rect.x as usize * bpp;
            frame.pixels[at..at + row].copy_from_slice(src);
        }
        if entry.current == slot {
            let from = entry.generation;
            entry.generation = next_generation();
            self.edits.push(Edit {
                id,
                from,
                to: entry.generation,
                rect,
            });
            self.dirty_images.insert(id);
        }
    }

    /// Tolerant like `Placement`: a rehydrate can name the live frame
    /// of an image a later eviction in the same drain removed. An
    /// unfinished frame is dropped the same way, so the renderer is
    /// never handed a frame whose bytes are still arriving.
    fn apply_show_frame(&mut self, id: ImageId, number: NonZeroU32) {
        let slot = number.get() as usize - 1;
        let Some(entry) = self.images.get_mut(&id) else {
            return;
        };
        if !entry.frames.get(slot).is_some_and(|f| f.complete) || slot == entry.current {
            return;
        }
        entry.current = slot;
        entry.drawable = true;
        entry.generation = next_generation();
        // The renderer keys its atlas by image id, so a frame swap is a
        // re-upload of the id.
        self.dirty_images.insert(id);
    }

    fn apply_delete(&mut self, id: ImageId) {
        // Aborts a transfer into this image rather than leaving one
        // pointed at a slot the removal takes away: an eviction can
        // land between a header and its chunks on the rehydrate path.
        if self.active.as_ref().is_some_and(|open| open.id == id) {
            self.active = None;
        }
        // A drain that creates and drops an image in one cycle ships its
        // placements but not its bytes, so they go even when it is absent.
        self.placements.remove_image(id);
        self.virtual_placements.retain(|v| v.image_id != id);
        if let Some(mut entry) = self.images.remove(&id) {
            self.retained -= Self::bytes_of(&entry);
            if let Some(root) = entry.frames.first_mut() {
                self.recycle(std::mem::take(&mut root.pixels));
            }
            self.image_order.retain(|x| *x != id);
            self.dirty_images.remove(&id);
        }
    }

    fn apply_placement(&mut self, placement: ClientPlacement) {
        self.placements.upsert(placement);
    }

    /// One `(image_id, placement_id)` names a direct or a virtual
    /// placement, so the removal looks in both.
    fn apply_placement_removed(&mut self, image_id: ImageId, placement_id: Option<PlacementId>) {
        self.placements.remove((image_id, placement_id));
        self.virtual_placements
            .retain(|v| !(v.image_id == image_id && v.placement_id == placement_id));
    }

    /// The rule of [`felis_grid::images::Placements::upsert_virtual`].
    fn apply_virtual_placement(&mut self, placement: VirtualPlacement) {
        if let Some(slot) = self.virtual_placements.iter_mut().find(|v| {
            v.image_id == placement.image_id
                && (placement.placement_id.is_none() || v.placement_id == placement.placement_id)
        }) {
            *slot = placement;
        } else {
            self.virtual_placements.push(placement);
        }
    }
}

impl LayoutImages for ImageShadow {
    fn drawable_size(&self, id: ImageId) -> Option<(u32, u32)> {
        let image = self.images.get(&id)?;
        image.drawable.then_some((image.width, image.height))
    }

    fn stack_rank(&self, id: ImageId) -> u64 {
        self.images.get(&id).map_or(u64::MAX, |image| image.rank)
    }
}

/// Whether applying `msg` can change what is drawn: a client that painted
/// for every chunk would encode one frame each. A new image's header can,
/// since a same-id replacement hides the image it replaces.
#[must_use]
pub const fn image_needs_repaint(msg: &ImageMsg) -> bool {
    match msg {
        ImageMsg::Chunk { .. }
        | ImageMsg::Header {
            target: ImageTarget::Frame { .. } | ImageTarget::Region { .. },
            ..
        } => false,
        ImageMsg::Header {
            target: ImageTarget::New { .. },
            ..
        }
        | ImageMsg::Complete { .. }
        | ImageMsg::Delete { .. }
        | ImageMsg::Placement { .. }
        | ImageMsg::PlacementRemoved { .. }
        | ImageMsg::VirtualPlacement { .. }
        | ImageMsg::PlacementsShifted { .. }
        | ImageMsg::ShowFrame { .. } => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_image_repaints_at_its_ends_and_not_for_its_bytes() {
        let bytes = ImageMsg::Chunk {
            id: ImageId(1),
            bytes: vec![0; 4].into(),
        };
        let complete = ImageMsg::Complete { id: ImageId(1) };
        assert!(image_needs_repaint(&header(1, 4)));
        assert!(!image_needs_repaint(&bytes));
        assert!(image_needs_repaint(&complete));
    }

    /// Most fixtures below are claims the mirror must admit, so a
    /// refusal is a test failure rather than something to thread
    /// through every line; the limit tests call `apply` directly.
    trait ApplyOk {
        fn apply_ok(&mut self, msg: &ImageMsg);
    }

    impl ApplyOk for ImageShadow {
        fn apply_ok(&mut self, msg: &ImageMsg) {
            self.apply(msg).unwrap();
        }
    }

    /// A `total / 4 × 1` RGBA image, so `total` is the byte length of
    /// every buffer this image carries.
    fn header(id: u32, total: u64) -> ImageMsg {
        assert_eq!(total % 4, 0, "an RGBA row is four bytes per pixel");
        ImageMsg::Header {
            id: ImageId(id),
            target: ImageTarget::New {
                width: u32::try_from(total / 4).unwrap(),
                height: 1,
                format: ImageFormat::Rgba32,
                serial: None,
            },
        }
    }

    fn serial_header(id: u32, serial: u64) -> ImageMsg {
        ImageMsg::Header {
            id: ImageId(id),
            target: ImageTarget::New {
                width: 1,
                height: 1,
                format: ImageFormat::Rgba32,
                serial: Some(serial),
            },
        }
    }

    #[test]
    fn an_image_ranks_by_the_daemon_s_serial_whatever_order_it_arrives_in() {
        let mut s = ImageShadow::new();
        s.apply_ok(&serial_header(2, 8));
        close(&mut s, 2, 4);
        s.apply_ok(&serial_header(1, 3));
        close(&mut s, 1, 4);
        assert_eq!((s.stack_rank(ImageId(1)), s.stack_rank(ImageId(2))), (3, 8));
    }

    #[test]
    fn without_a_serial_an_image_ranks_by_first_arrival_and_a_resend_keeps_it() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 4), vec![0; 4]);
        transfer(&mut s, &header(2, 4), vec![0; 4]);
        transfer(&mut s, &header(1, 8), vec![0; 8]);
        assert!(s.stack_rank(ImageId(1)) < s.stack_rank(ImageId(2)));
        s.apply_ok(&ImageMsg::Delete { id: ImageId(1) });
        transfer(&mut s, &header(1, 4), vec![0; 4]);
        assert!(
            s.stack_rank(ImageId(1)) > s.stack_rank(ImageId(2)),
            "a deleted id comes back as a new image"
        );
    }

    fn frame_header(id: u32, number: u32) -> ImageMsg {
        ImageMsg::Header {
            id: ImageId(id),
            target: ImageTarget::Frame {
                number: NonZeroU32::new(number).unwrap(),
            },
        }
    }

    fn chunk(id: u32, bytes: Vec<u8>) -> ImageMsg {
        ImageMsg::Chunk {
            id: ImageId(id),
            bytes: bytes.into(),
        }
    }

    fn complete(id: u32) -> ImageMsg {
        ImageMsg::Complete { id: ImageId(id) }
    }

    fn show_frame(id: u32, number: u32) -> ImageMsg {
        ImageMsg::ShowFrame {
            id: ImageId(id),
            number: NonZeroU32::new(number).unwrap(),
        }
    }

    fn close(s: &mut ImageShadow, id: u32, len: usize) {
        s.apply_ok(&chunk(id, vec![0u8; len]));
        s.apply_ok(&complete(id));
    }

    fn transfer(shadow: &mut ImageShadow, msg: &ImageMsg, pixels: Vec<u8>) {
        let id = match msg {
            ImageMsg::Header { id, .. } => id.0,
            _ => unreachable!("transfer starts at a header"),
        };
        shadow.apply_ok(msg);
        shadow.apply_ok(&chunk(id, pixels));
        shadow.apply_ok(&complete(id));
    }

    fn placement(image_id: u32, placement_id: Option<u32>, z: i32) -> ImageMsg {
        ImageMsg::Placement {
            image_id: ImageId(image_id),
            placement_id: placement_id.map(PlacementId),
            anchor_row: 1,
            anchor_col: 1,
            cols: 4,
            rows: 2,
            source: None,
            z_index: z,
            requested: None,
            serial: None,
        }
    }

    fn virtual_placement(image_id: u32, placement_id: Option<u32>, cols: u16) -> ImageMsg {
        ImageMsg::VirtualPlacement {
            image_id: ImageId(image_id),
            placement_id: placement_id.map(PlacementId),
            cols,
            rows: 2,
            z_index: 0,
        }
    }

    #[test]
    fn virtual_placement_upserts_one_extent_per_placement() {
        // Pins: a re-emission (rehydrate, alt-screen restore) overwrites
        // in place, or the renderer sizes tiles against a stale entry.
        let mut s = ImageShadow::new();
        s.apply_ok(&virtual_placement(12, Some(1), 4));
        s.apply_ok(&virtual_placement(13, Some(1), 6));
        s.apply_ok(&virtual_placement(12, Some(2), 5));
        s.apply_ok(&virtual_placement(12, Some(1), 8));
        let extents: Vec<_> = s
            .virtual_placements()
            .iter()
            .map(|v| (v.image_id, v.cols))
            .collect();
        assert_eq!(
            extents,
            vec![(ImageId(12), 8), (ImageId(13), 6), (ImageId(12), 5)]
        );
    }

    /// A minor-0 daemon sends no id and keeps one extent per image.
    #[test]
    fn a_virtual_placement_without_an_id_keeps_one_extent_per_image() {
        let mut s = ImageShadow::new();
        s.apply_ok(&virtual_placement(12, None, 4));
        s.apply_ok(&virtual_placement(12, None, 8));
        let extents: Vec<_> = s.virtual_placements().iter().map(|v| v.cols).collect();
        assert_eq!(extents, vec![8]);
    }

    #[test]
    fn a_placement_removal_drops_the_virtual_placement_it_names() {
        let mut s = ImageShadow::new();
        s.apply_ok(&virtual_placement(12, Some(1), 4));
        s.apply_ok(&virtual_placement(12, Some(2), 6));
        s.apply_ok(&ImageMsg::PlacementRemoved {
            image_id: ImageId(12),
            placement_id: Some(PlacementId(1)),
        });
        let extents: Vec<_> = s.virtual_placements().iter().map(|v| v.cols).collect();
        assert_eq!(extents, vec![6]);
    }

    /// A daemon restored from a dump written before virtual placements
    /// had ids names one by its image alone.
    #[test]
    fn a_placement_removal_without_an_id_drops_a_virtual_placement_without_one() {
        let mut s = ImageShadow::new();
        s.apply_ok(&virtual_placement(12, None, 4));
        s.apply_ok(&ImageMsg::PlacementRemoved {
            image_id: ImageId(12),
            placement_id: None,
        });
        assert_eq!(s.virtual_placements(), []);
    }

    #[test]
    fn a_delete_drops_the_placements_of_an_image_never_received() {
        let mut s = ImageShadow::new();
        s.apply_ok(&placement(12, Some(1), 0));
        s.apply_ok(&virtual_placement(12, Some(2), 4));
        s.apply_ok(&ImageMsg::Delete { id: ImageId(12) });
        assert!(s.is_empty());
    }

    #[test]
    fn delete_drops_the_virtual_extent_with_the_image() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(12, 16), vec![0xAA; 16]);
        s.apply_ok(&virtual_placement(12, Some(1), 4));
        s.apply_ok(&ImageMsg::Delete { id: ImageId(12) });
        assert_eq!(s.virtual_placements(), []);
        assert!(s.is_empty(), "nothing may survive the image");
    }

    #[test]
    fn header_chunk_complete_fills_buffer_and_marks_complete() {
        let mut s = ImageShadow::new();
        s.apply_ok(&header(7, 16));
        s.apply_ok(&chunk(7, vec![0xAA; 8]));
        s.apply_ok(&chunk(7, vec![0xBB; 8]));
        s.apply_ok(&complete(7));
        let img = s.image(ImageId(7)).expect("image present after Complete");
        assert!(img.is_complete(), "Complete flips the renderable flag");
        assert_eq!(img.pixels().len(), 16);
        assert_eq!(&img.pixels()[0..8], &[0xAA; 8]);
        assert_eq!(&img.pixels()[8..16], &[0xBB; 8], "chunks append in order");
    }

    #[test]
    fn complete_pushes_id_into_dirty_set() {
        // Pins: `Complete` is the upload gate, not `Header`.
        let mut s = ImageShadow::new();
        s.apply_ok(&header(3, 4));
        assert!(
            s.take_dirty_images().is_empty(),
            "Header alone is not dirty"
        );
        s.apply_ok(&chunk(3, vec![0xCC; 4]));
        assert!(s.take_dirty_images().is_empty(), "Chunk alone is not dirty");
        s.apply_ok(&complete(3));
        assert_eq!(s.take_dirty_images(), vec![ImageId(3)]);
        assert_eq!(s.take_dirty_images(), Vec::<ImageId>::new());
    }

    #[test]
    fn dirty_ids_drain_in_insertion_order_not_hash_order() {
        // Pins: the drain follows `image_order`, not `HashSet` iteration.
        let mut s = ImageShadow::new();
        for id in [42u32, 7, 19, 3, 91] {
            transfer(&mut s, &header(id, 4), vec![0; 4]);
        }
        let drained = s.take_dirty_images();
        assert_eq!(
            drained,
            vec![
                ImageId(42),
                ImageId(7),
                ImageId(19),
                ImageId(3),
                ImageId(91)
            ],
            "dirty drain must follow insertion order",
        );
    }

    #[test]
    fn delete_drops_image_and_its_placements() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(5, 4), vec![0; 4]);
        s.apply_ok(&placement(5, Some(1), 0));
        s.apply_ok(&placement(5, Some(2), 0));
        s.apply_ok(&ImageMsg::Delete { id: ImageId(5) });
        assert!(s.image(ImageId(5)).is_none());
        assert!(
            s.placements().next().is_none(),
            "every placement referencing the deleted id is dropped",
        );
    }

    #[test]
    fn placement_upsert_replaces_same_key() {
        // Mirrors `felis_grid::images::Placements::upsert`.
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(11, 4), vec![0; 4]);
        s.apply_ok(&placement(11, Some(1), 0));
        s.apply_ok(&placement(11, Some(1), 5)); // same key, new z
        let z: Vec<_> = s.placements().map(|p| p.z_index).collect();
        assert_eq!(z, [5]);
    }

    /// Pins: anchors shift into scrollback coordinates (negative rows)
    /// and entries survive until an explicit `PlacementRemoved`.
    #[test]
    fn placements_shifted_moves_anchors_and_keeps_scrolled_out_entries() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(4, 4), vec![0; 4]);
        s.apply_ok(&placement(4, None, 0)); // anchor_row: 1
        s.apply_ok(&ImageMsg::PlacementsShifted { lines: 3 });
        let rows = |s: &ImageShadow| s.placements().map(|p| p.anchor_row).collect::<Vec<_>>();
        assert_eq!(
            rows(&s),
            [-2],
            "anchor must shift into scrollback coordinates, not clamp or drop",
        );
        s.apply_ok(&ImageMsg::PlacementsShifted { lines: 5 });
        assert_eq!(rows(&s), [-7]);
        s.apply_ok(&ImageMsg::PlacementRemoved {
            image_id: ImageId(4),
            placement_id: None,
        });
        assert_eq!(rows(&s), Vec::<i32>::new());
    }

    /// Removals leave holes that a later sweep closes; neither may
    /// reorder the survivors or point an upsert at the wrong entry.
    #[test]
    fn placements_keep_arrival_order_across_removals_and_upserts() {
        let mut s = ImageShadow::new();
        for p in 1..=10 {
            s.apply_ok(&placement(3, Some(p), 0));
        }
        for p in [2, 3, 5, 6, 8, 9, 10] {
            s.apply_ok(&ImageMsg::PlacementRemoved {
                image_id: ImageId(3),
                placement_id: Some(PlacementId(p)),
            });
        }
        s.apply_ok(&placement(3, Some(4), 7));
        s.apply_ok(&placement(3, Some(2), 0));
        s.apply_ok(&placement(3, Some(1), 9));
        let held: Vec<_> = s
            .placements()
            .map(|p| (p.placement_id.unwrap().0, p.z_index))
            .collect();
        assert_eq!(held, [(1, 9), (4, 7), (7, 0), (2, 0)]);
    }

    #[test]
    fn placement_removed_drops_only_the_matching_key() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(2, 4), vec![0; 4]);
        s.apply_ok(&placement(2, Some(1), 0));
        s.apply_ok(&placement(2, Some(2), 0));
        s.apply_ok(&placement(2, None, 0));
        s.apply_ok(&ImageMsg::PlacementRemoved {
            image_id: ImageId(2),
            placement_id: Some(PlacementId(2)),
        });
        let keys: Vec<_> = s.placements().map(|p| p.placement_id).collect();
        assert_eq!(keys, vec![Some(PlacementId(1)), None]);
    }

    #[test]
    fn a_fresh_header_replaces_the_image_and_clears_dirty() {
        // Pins: the `New` target is a re-transmission, not an edit.
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(8, 4), vec![0xFF; 4]);
        transfer(&mut s, &frame_header(8, 2), vec![0xEE; 4]);
        assert_ne!(s.take_dirty_images(), Vec::<ImageId>::new());

        s.apply_ok(&header(8, 8));
        let img = s.image(ImageId(8)).unwrap();
        assert!(
            img.pixels().is_empty(),
            "no bytes until the replacement completes"
        );
        assert!(!img.is_complete());
        assert_eq!(img.frame_count(), 1, "replacement resets to a single frame");
        assert!(
            s.take_dirty_images().is_empty(),
            "the replacement header un-dirties the id",
        );
    }

    #[test]
    fn frame_transmission_appends_and_show_frame_switches_current() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(7, 4), vec![0xAA; 4]);
        assert_eq!(s.take_dirty_images(), vec![ImageId(7)]);
        transfer(&mut s, &frame_header(7, 2), vec![0xBB; 4]);
        let img = s.image(ImageId(7)).unwrap();
        assert_eq!(img.frame_count(), 2);
        assert_eq!(img.current_frame(), 0, "still showing root until ShowFrame");
        assert_eq!(s.take_dirty_images(), Vec::<ImageId>::new());
        s.apply_ok(&show_frame(7, 2));
        let img = s.image(ImageId(7)).unwrap();
        assert_eq!(img.current_frame(), 1, "frame 2 on the wire is index 1");
        assert_eq!(
            img.pixels(),
            &[0xBB; 4],
            "pixels() follows the current frame"
        );
        assert_eq!(
            s.take_dirty_images(),
            vec![ImageId(7)],
            "ShowFrame re-dirties so the renderer re-uploads the new frame",
        );
    }

    #[test]
    fn show_frame_out_of_range_or_unchanged_is_a_noop() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 4), vec![0; 4]);
        s.take_dirty_images();
        s.apply_ok(&show_frame(1, 1)); // already current
        s.apply_ok(&show_frame(1, 9)); // never transferred
        assert_eq!(s.take_dirty_images(), Vec::<ImageId>::new());
        assert_eq!(s.image(ImageId(1)).unwrap().current_frame(), 0);
    }

    #[test]
    fn show_frame_naming_a_frame_still_in_transfer_is_a_noop() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 4), vec![0xAA; 4]);
        s.apply_ok(&frame_header(1, 2));
        s.take_dirty_images();
        s.apply_ok(&show_frame(1, 2));
        assert_eq!(s.take_dirty_images(), Vec::<ImageId>::new());
        assert_eq!(
            s.image(ImageId(1)).unwrap().current_frame(),
            0,
            "an open frame has no bytes to show",
        );
    }

    #[test]
    fn editing_the_root_frame_redirties_without_dropping_frames() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(2, 4), vec![0xAA; 4]);
        transfer(&mut s, &frame_header(2, 2), vec![0xBB; 4]);
        s.take_dirty_images();
        transfer(&mut s, &frame_header(2, 1), vec![0x11; 4]);
        assert_eq!(s.take_dirty_images(), vec![ImageId(2)]);
        let img = s.image(ImageId(2)).unwrap();
        assert_eq!(img.pixels(), &[0x11; 4]);
        assert_eq!(img.frame_count(), 2, "a root edit keeps the frame list");
    }

    #[test]
    fn a_frame_number_past_the_append_point_is_refused() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 4), vec![0; 4]);
        let err = s.apply(&frame_header(1, 3)).unwrap_err();
        assert_eq!(
            err,
            ImageShadowError::FrameNumberSkipsAhead {
                id: 1,
                number: 3,
                have: 1,
            }
        );
        assert_eq!(s.image(ImageId(1)).unwrap().frame_count(), 1);
    }

    #[test]
    fn a_frame_header_for_an_image_the_mirror_lacks_is_refused() {
        let mut s = ImageShadow::new();
        assert_eq!(
            s.apply(&frame_header(99, 1)).unwrap_err(),
            ImageShadowError::FrameForUnknownImage { id: 99 }
        );
    }

    #[test]
    fn a_frame_number_past_the_cap_is_refused() {
        let mut s = ImageShadow::new();
        for number in [u32::try_from(MAX_IMAGE_FRAMES).unwrap() + 1, u32::MAX] {
            assert_eq!(
                s.apply(&frame_header(1, number)).unwrap_err(),
                ImageShadowError::FrameIndex { id: 1, number }
            );
        }
    }

    #[test]
    fn pixel_bytes_outside_an_open_transfer_are_refused() {
        let mut s = ImageShadow::new();
        assert_eq!(
            s.apply(&chunk(1, vec![0; 4])).unwrap_err(),
            ImageShadowError::ChunkWithoutHeader { id: 1 }
        );
        assert_eq!(
            s.apply(&complete(1)).unwrap_err(),
            ImageShadowError::CompleteWithoutHeader { id: 1 }
        );
        transfer(&mut s, &header(1, 4), vec![0; 4]);
        assert_eq!(
            s.apply(&chunk(1, vec![0; 4])).unwrap_err(),
            ImageShadowError::ChunkWithoutHeader { id: 1 }
        );
    }

    #[test]
    fn a_second_header_while_a_transfer_is_open_is_refused() {
        let mut s = ImageShadow::new();
        s.apply_ok(&header(1, 4));
        assert_eq!(
            s.apply(&header(2, 4)).unwrap_err(),
            ImageShadowError::HeaderWhileActive { id: 2, open: 1 }
        );
        assert!(s.image(ImageId(2)).is_none());
        assert_eq!(
            s.apply(&frame_header(1, 1)).unwrap_err(),
            ImageShadowError::HeaderWhileActive { id: 1, open: 1 }
        );
    }

    #[test]
    fn a_chunk_or_completion_naming_another_image_is_refused() {
        let mut s = ImageShadow::new();
        s.apply_ok(&header(1, 4));
        assert_eq!(
            s.apply(&chunk(2, vec![0; 4])).unwrap_err(),
            ImageShadowError::TransferIdMismatch { open: 1, named: 2 }
        );
        assert_eq!(
            s.apply(&complete(2)).unwrap_err(),
            ImageShadowError::TransferIdMismatch { open: 1, named: 2 }
        );
    }

    #[test]
    fn a_transfer_that_does_not_deliver_its_exact_byte_count_is_refused() {
        let mut s = ImageShadow::new();
        s.apply_ok(&header(1, 8));
        s.apply_ok(&chunk(1, vec![0xAA; 4]));
        assert_eq!(
            s.apply(&complete(1)).unwrap_err(),
            ImageShadowError::IncompleteComplete {
                id: 1,
                expected: 8,
                received: 4,
            }
        );
        assert_eq!(
            s.apply(&chunk(1, vec![0xBB; 5])).unwrap_err(),
            ImageShadowError::ChunkOverrun {
                id: 1,
                expected: 8,
                received: 9,
            }
        );
        assert!(
            !s.image(ImageId(1)).unwrap().is_complete(),
            "neither refusal may have marked the buffer renderable",
        );
    }

    #[test]
    fn a_zero_length_chunk_is_a_no_op_the_transfer_survives() {
        // The producer never emits one, but accepting it costs nothing
        // and refusing it would make a keepalive fatal.
        let mut s = ImageShadow::new();
        s.apply_ok(&header(1, 4));
        s.apply_ok(&chunk(1, Vec::new()));
        s.apply_ok(&chunk(1, vec![0xAA; 4]));
        s.apply_ok(&chunk(1, Vec::new()));
        s.apply_ok(&complete(1));
        assert!(s.image(ImageId(1)).unwrap().is_complete());
    }

    #[test]
    fn deleting_the_image_under_an_open_transfer_aborts_it() {
        let mut s = ImageShadow::new();
        s.apply_ok(&header(1, 4));
        s.apply_ok(&ImageMsg::Delete { id: ImageId(1) });
        assert_eq!(
            s.apply(&chunk(1, vec![0; 4])).unwrap_err(),
            ImageShadowError::ChunkWithoutHeader { id: 1 },
        );
        transfer(&mut s, &header(1, 4), vec![0xAA; 4]);
        assert!(s.image(ImageId(1)).unwrap().is_complete());
    }

    /// What a one-frame entry costs the aggregate: the pixels it claims
    /// plus the records the mirror is billed for alongside them.
    fn entry_cost(pixels: usize) -> usize {
        ENTRY_OVERHEAD + FRAME_OVERHEAD + pixels
    }

    /// The per-image cap is admitted exactly; one pixel past it leaves
    /// the mirror untouched, which is the point: a refusal that had
    /// already inserted a half-entry would be a partial mutation the
    /// connection teardown could not undo.
    #[test]
    fn a_header_over_the_per_image_cap_is_refused_without_touching_the_mirror() {
        let mut s = ImageShadow::new();
        s.apply_ok(&header(1, MAX_IMAGE_BYTES));
        close(&mut s, 1, MAX_IMAGE_BYTES as usize);
        assert_eq!(s.retained_bytes(), entry_cost(MAX_IMAGE_BYTES as usize));

        let err = s.apply(&header(2, MAX_IMAGE_BYTES + 4)).unwrap_err();
        assert_eq!(
            err,
            ImageShadowError::ImageBytes {
                id: 2,
                claimed: MAX_IMAGE_BYTES + 4,
            }
        );
        assert!(s.image(ImageId(2)).is_none());
        assert_eq!(s.retained_bytes(), entry_cost(MAX_IMAGE_BYTES as usize));
    }

    /// The aggregate is the mirror's own bound, not an echo of the
    /// daemon's: it is what stops a sequence of individually-legal
    /// headers from adding up past the session store's size.
    #[test]
    fn the_session_aggregate_admits_its_last_bytes_and_refuses_the_next() {
        let mut s = ImageShadow::new();
        let per_image = entry_cost(MAX_IMAGE_BYTES as usize);
        let count = MAX_SESSION_IMAGE_BYTES / per_image;
        for id in 0..count {
            s.apply_ok(&header(id as u32, MAX_IMAGE_BYTES));
            close(&mut s, id as u32, MAX_IMAGE_BYTES as usize);
        }
        let used = count * per_image;
        assert_eq!(s.retained_bytes(), used);

        // The largest claim that still fits, rounded to a whole pixel.
        let last = (MAX_SESSION_IMAGE_BYTES - used - (ENTRY_OVERHEAD + FRAME_OVERHEAD)) & !3;
        s.apply_ok(&header(8, last as u64));
        close(&mut s, 8, last);
        assert_eq!(s.retained_bytes(), used + entry_cost(last));
        assert!(s.retained_bytes() <= MAX_SESSION_IMAGE_BYTES);

        assert!(matches!(
            s.apply(&header(9, 4)).unwrap_err(),
            ImageShadowError::SessionBytes { id: 9, .. }
        ));
        assert!(s.image(ImageId(9)).is_none());

        // A replacement under a live id spends only the difference, or
        // no full store could ever be re-transmitted.
        s.apply_ok(&header(0, MAX_IMAGE_BYTES));
        close(&mut s, 0, MAX_IMAGE_BYTES as usize);
        s.apply_ok(&header(0, 4));
        close(&mut s, 0, 4);
        assert_eq!(
            s.retained_bytes(),
            used - per_image + entry_cost(last) + entry_cost(4)
        );

        s.apply_ok(&ImageMsg::Delete { id: ImageId(1) });
        assert_eq!(
            s.retained_bytes(),
            used - 2 * per_image + entry_cost(last) + entry_cost(4),
            "a delete releases the whole entry's bytes",
        );
    }

    fn generation(s: &ImageShadow, id: u32) -> u64 {
        s.image(ImageId(id)).expect("image held").generation()
    }

    fn drawable(s: &ImageShadow, id: u32) -> Option<(u32, u32)> {
        s.drawable_size(ImageId(id))
    }

    #[test]
    fn an_image_draws_only_once_its_displayed_frame_completes() {
        let mut s = ImageShadow::new();
        s.apply_ok(&header(1, 8));
        assert_eq!(drawable(&s, 1), None);
        let opened = generation(&s, 1);
        close(&mut s, 1, 8);
        assert_eq!(drawable(&s, 1), Some((2, 1)));
        assert!(generation(&s, 1) > opened);
    }

    /// kitty frees an image's pixels when a same-id transmission starts,
    /// so the image vanishes until that transmission completes, and a
    /// conversion started before it fails the generation check.
    #[test]
    fn a_replacement_header_hides_the_image_until_its_complete() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 8), vec![0u8; 8]);
        let shown = generation(&s, 1);
        s.apply_ok(&header(1, 16));
        assert_eq!(drawable(&s, 1), None);
        let replacing = generation(&s, 1);
        assert!(replacing > shown);
        close(&mut s, 1, 16);
        assert_eq!(drawable(&s, 1), Some((4, 1)));
        assert!(generation(&s, 1) > replacing);
    }

    #[test]
    fn a_frame_transfer_off_screen_leaves_the_displayed_image_untouched() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 8), vec![0u8; 8]);
        let shown = generation(&s, 1);
        s.apply_ok(&frame_header(1, 2));
        assert_eq!((drawable(&s, 1), generation(&s, 1)), (Some((2, 1)), shown));
        s.apply_ok(&chunk(1, vec![0u8; 8]));
        assert_eq!((drawable(&s, 1), generation(&s, 1)), (Some((2, 1)), shown));
        s.apply_ok(&complete(1));
        assert_eq!((drawable(&s, 1), generation(&s, 1)), (Some((2, 1)), shown));
        s.apply_ok(&show_frame(1, 2));
        assert!(generation(&s, 1) > shown);
        assert_eq!(drawable(&s, 1), Some((2, 1)));
    }

    /// Until the new pixels complete, the frame keeps showing, and an
    /// atlas reset that re-reads it must find what was on screen.
    #[test]
    fn re_sending_the_displayed_frame_keeps_its_pixels_until_complete() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 4), vec![1, 2, 3, 4]);
        s.take_dirty_images();
        let shown = generation(&s, 1);
        let before = s.retained_bytes();
        s.apply_ok(&frame_header(1, 1));
        s.apply_ok(&chunk(1, vec![5, 6, 7, 8]));
        let image = s.image(ImageId(1)).unwrap();
        assert_eq!(image.pixels(), [1, 2, 3, 4]);
        assert_eq!((drawable(&s, 1), generation(&s, 1)), (Some((1, 1)), shown));
        assert_eq!(s.take_dirty_images(), []);
        s.apply_ok(&complete(1));
        assert_eq!(s.image(ImageId(1)).unwrap().pixels(), [5, 6, 7, 8]);
        assert!(generation(&s, 1) > shown);
        assert_eq!(s.take_dirty_images(), [ImageId(1)]);
        assert_eq!(s.retained_bytes(), before);
    }

    /// Nothing a frontend can read: the pixels, the frame list, or the
    /// widened copy.
    fn observable(s: &ImageShadow, id: u32) -> Vec<u8> {
        let image = s.image(ImageId(id)).unwrap();
        let mut out = image.pixels().to_vec();
        for frame in &image.frames {
            out.extend_from_slice(&frame.pixels);
        }
        let mut rgba = Vec::new();
        image.write_rgba8(&mut rgba);
        out.extend(rgba);
        out
    }

    /// A deleted image's buffer goes to the next transfer of its length,
    /// which must not show it before its own bytes complete.
    #[test]
    fn a_reused_buffer_shows_nothing_of_its_previous_image_mid_transfer() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 8), vec![0xAA; 8]);
        s.apply_ok(&ImageMsg::Delete { id: ImageId(1) });
        s.apply_ok(&header(2, 8));
        assert_eq!(observable(&s, 2), Vec::<u8>::new());
        s.apply_ok(&chunk(2, vec![0xBB; 4]));
        assert_eq!(observable(&s, 2), Vec::<u8>::new());
        assert_eq!(drawable(&s, 2), None);
    }

    /// The same for a replacement under one id and for an animation
    /// frame, whose old bytes become the reused buffer.
    #[test]
    fn a_replaced_image_or_frame_shows_none_of_its_old_bytes_mid_transfer() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 8), vec![0xAA; 8]);
        s.apply_ok(&header(1, 8));
        s.apply_ok(&chunk(1, vec![0xBB; 4]));
        assert_eq!(observable(&s, 1), Vec::<u8>::new());
        s.apply_ok(&chunk(1, vec![0xBB; 4]));
        s.apply_ok(&complete(1));
        transfer(&mut s, &frame_header(1, 2), vec![0xCC; 8]);
        transfer(&mut s, &frame_header(1, 3), vec![0xDD; 8]);
        s.apply_ok(&frame_header(1, 2));
        s.apply_ok(&chunk(1, vec![0xEE; 4]));
        let image = s.image(ImageId(1)).unwrap();
        let frames: Vec<_> = image.frames.iter().map(|f| f.pixels.clone()).collect();
        assert_eq!(frames, [vec![0xBB; 8], Vec::new(), vec![0xDD; 8]]);
    }

    /// Each completed re-send frees a buffer the next one reuses, which
    /// must never be the one on screen.
    #[test]
    fn a_half_sent_frame_never_shows_through_a_reused_buffer() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 4), vec![1, 2, 3, 4]);
        for n in 1..=3u8 {
            let shown = s.image(ImageId(1)).unwrap().pixels().to_vec();
            s.apply_ok(&frame_header(1, 1));
            s.apply_ok(&chunk(1, vec![10 * n; 2]));
            assert_eq!(s.image(ImageId(1)).unwrap().pixels(), shown, "send {n}");
            s.apply_ok(&chunk(1, vec![10 * n + 1; 2]));
            s.apply_ok(&complete(1));
            assert_eq!(
                s.image(ImageId(1)).unwrap().pixels(),
                [10 * n, 10 * n, 10 * n + 1, 10 * n + 1]
            );
        }
    }

    /// A replaced or deleted image's buffer is reused by the next
    /// transfer of its length, so the transfer must overwrite all of it.
    #[test]
    fn a_reused_buffer_carries_nothing_of_its_previous_image_once_complete() {
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 8), vec![0xAA; 8]);
        transfer(&mut s, &header(1, 8), vec![0xBB; 8]);
        assert_eq!(s.image(ImageId(1)).unwrap().pixels(), [0xBB; 8]);
        s.apply_ok(&ImageMsg::Delete { id: ImageId(1) });
        transfer(&mut s, &header(2, 8), vec![0xCC; 8]);
        assert_eq!(s.image(ImageId(2)).unwrap().pixels(), [0xCC; 8]);
        transfer(&mut s, &frame_header(2, 2), vec![0xDD; 8]);
        transfer(&mut s, &frame_header(2, 2), vec![0xEE; 8]);
        s.apply_ok(&show_frame(2, 2));
        assert_eq!(s.image(ImageId(2)).unwrap().pixels(), [0xEE; 8]);
    }

    /// The daemon edits a frame in place and admits the edit at the cap,
    /// so the mirror must not refuse it for the copy it stages.
    #[test]
    fn re_sending_the_displayed_frame_is_admitted_at_the_session_cap() {
        let mut s = ImageShadow::new();
        let per_image = entry_cost(MAX_IMAGE_BYTES as usize);
        let count = MAX_SESSION_IMAGE_BYTES / per_image;
        for id in 0..count {
            s.apply_ok(&header(id as u32, MAX_IMAGE_BYTES));
            close(&mut s, id as u32, MAX_IMAGE_BYTES as usize);
        }
        let full = s.retained_bytes();
        assert!(full + per_image > MAX_SESSION_IMAGE_BYTES);
        s.apply_ok(&frame_header(0, 1));
        assert_eq!(s.retained_bytes(), full);
        close(&mut s, 0, MAX_IMAGE_BYTES as usize);
        assert_eq!(s.retained_bytes(), full);
        s.apply_ok(&frame_header(0, 1));
        s.apply_ok(&ImageMsg::Delete { id: ImageId(0) });
        assert_eq!(s.retained_bytes(), full - per_image);
    }

    #[test]
    fn generations_never_repeat_across_a_new_shadow() {
        let mut old = ImageShadow::new();
        transfer(&mut old, &header(1, 4), vec![0u8; 4]);
        let mut new = ImageShadow::new();
        transfer(&mut new, &header(1, 4), vec![0u8; 4]);
        assert_ne!(generation(&old, 1), generation(&new, 1));
    }

    #[test]
    fn rgb_pixels_widen_to_opaque_rgba() {
        let mut s = ImageShadow::new();
        let rgb = ImageMsg::Header {
            id: ImageId(1),
            target: ImageTarget::New {
                width: 2,
                height: 1,
                format: ImageFormat::Rgb24,
                serial: None,
            },
        };
        transfer(&mut s, &rgb, vec![1, 2, 3, 4, 5, 6]);
        let mut out = vec![9; 3];
        s.image(ImageId(1)).unwrap().write_rgba8(&mut out);
        assert_eq!(out, [1, 2, 3, 0xFF, 4, 5, 6, 0xFF]);

        transfer(&mut s, &header(2, 4), vec![7, 8, 9, 10]);
        s.image(ImageId(2)).unwrap().write_rgba8(&mut out);
        assert_eq!(out, [7, 8, 9, 10]);
    }

    #[test]
    fn layout_skips_an_image_mid_replacement() {
        let screen = felis_grid::Grid::new(4, 4);
        let mut s = ImageShadow::new();
        transfer(&mut s, &header(1, 8), vec![0u8; 8]);
        s.apply_ok(&placement(1, None, 0));
        let mut layout = ImageLayout::new();
        s.layout_into(&mut layout, screen.screen(), (8.0, 16.0), 0);
        assert_eq!(layout.above_text().len(), 1);
        s.apply_ok(&header(1, 16));
        s.layout_into(&mut layout, screen.screen(), (8.0, 16.0), 0);
        assert_eq!(layout.above_text(), []);
        close(&mut s, 1, 16);
        s.layout_into(&mut layout, screen.screen(), (8.0, 16.0), 0);
        assert_eq!(layout.above_text()[0].image_size, [4, 1]);
    }

    /// A 4×3 RGB24 image whose pixel `i` is `[i, i, i]`, so a patched
    /// byte is told apart from every untouched one by position.
    fn rgb_grid(s: &mut ImageShadow, id: u32) {
        let new = ImageMsg::Header {
            id: ImageId(id),
            target: ImageTarget::New {
                width: 4,
                height: 3,
                format: ImageFormat::Rgb24,
                serial: None,
            },
        };
        transfer(s, &new, (0..12u8).flat_map(|i| [i; 3]).collect());
    }

    fn region(id: u32, number: u32, x: u32, y: u32, width: u32, height: u32) -> ImageMsg {
        ImageMsg::Header {
            id: ImageId(id),
            target: ImageTarget::Region {
                number: NonZeroU32::new(number).unwrap(),
                rect: SourceRect {
                    x,
                    y,
                    width,
                    height,
                },
            },
        }
    }

    #[test]
    fn a_region_patches_exactly_its_rectangle_of_the_named_frame() {
        let mut s = ImageShadow::new();
        rgb_grid(&mut s, 1);
        transfer(&mut s, &frame_header(1, 2), vec![0xEE; 36]);
        s.take_dirty_images();
        let shown = generation(&s, 1);
        transfer(
            &mut s,
            &region(1, 1, 1, 1, 2, 2),
            (0..12).map(|b| 0x80 | b).collect(),
        );

        let mut want: Vec<u8> = (0..12u8).flat_map(|i| [i; 3]).collect();
        for (r, start) in [(0u8, 15), (1, 27)] {
            want[start..start + 6]
                .copy_from_slice(&(0..6).map(|b| 0x80 | (r * 6 + b)).collect::<Vec<_>>());
        }
        let image = s.image(ImageId(1)).unwrap();
        assert_eq!(image.frames[0].pixels, want);
        assert_eq!(
            image.frames[1].pixels, [0xEE; 36],
            "another frame is untouched"
        );
        assert!(generation(&s, 1) > shown);
        assert_eq!(s.take_dirty_images(), [ImageId(1)]);
    }

    #[test]
    fn a_region_shows_nothing_until_its_complete() {
        let mut s = ImageShadow::new();
        rgb_grid(&mut s, 1);
        s.take_dirty_images();
        let (before, shown) = (
            s.image(ImageId(1)).unwrap().pixels().to_vec(),
            generation(&s, 1),
        );
        s.apply_ok(&region(1, 1, 0, 0, 4, 2));
        s.apply_ok(&chunk(1, vec![0xFF; 12]));
        assert_eq!(s.image(ImageId(1)).unwrap().pixels(), before);
        assert_eq!((drawable(&s, 1), generation(&s, 1)), (Some((4, 3)), shown));
        assert_eq!(s.take_dirty_images(), []);
        s.apply_ok(&chunk(1, vec![0xFF; 12]));
        s.apply_ok(&complete(1));
        assert_eq!(s.image(ImageId(1)).unwrap().pixels()[..24], [0xFF; 24]);
        assert_eq!(s.image(ImageId(1)).unwrap().pixels()[24..], before[24..]);
    }

    #[test]
    fn a_region_off_screen_leaves_the_displayed_frame_clean() {
        let mut s = ImageShadow::new();
        rgb_grid(&mut s, 1);
        transfer(&mut s, &frame_header(1, 2), vec![0; 36]);
        s.take_dirty_images();
        let shown = generation(&s, 1);
        transfer(&mut s, &region(1, 2, 3, 2, 1, 1), vec![9; 3]);
        assert_eq!((generation(&s, 1), s.take_dirty_images()), (shown, vec![]));
        assert_eq!(s.image(ImageId(1)).unwrap().frames[1].pixels[33..], [9; 3]);
    }

    #[test]
    fn a_region_costs_the_session_aggregate_nothing() {
        let mut s = ImageShadow::new();
        rgb_grid(&mut s, 1);
        let before = s.retained_bytes();
        transfer(&mut s, &region(1, 1, 0, 0, 4, 3), vec![1; 36]);
        assert_eq!(s.retained_bytes(), before);
    }

    /// Each refusal leaves the mirror as it was, and the next transfer
    /// still opens: nothing of the refused region is staged.
    #[test]
    fn a_region_the_mirror_cannot_patch_is_refused() {
        let mut s = ImageShadow::new();
        rgb_grid(&mut s, 1);
        let held = s.image(ImageId(1)).unwrap().pixels().to_vec();
        let cases = [
            (
                region(2, 1, 0, 0, 1, 1),
                ImageShadowError::FrameForUnknownImage { id: 2 },
            ),
            (
                region(1, 2, 0, 0, 1, 1),
                ImageShadowError::RegionForUnheldFrame {
                    id: 1,
                    number: 2,
                    have: 1,
                },
            ),
            (
                region(1, 1, 3, 0, 2, 1),
                ImageShadowError::RegionOutOfBounds {
                    id: 1,
                    width: 4,
                    height: 3,
                },
            ),
            (
                region(1, 1, 0, u32::MAX, 1, 2),
                ImageShadowError::RegionOutOfBounds {
                    id: 1,
                    width: 4,
                    height: 3,
                },
            ),
        ];
        for (msg, err) in cases {
            assert_eq!(s.apply(&msg), Err(err));
        }
        assert_eq!(s.image(ImageId(1)).unwrap().pixels(), held);
        transfer(&mut s, &region(1, 1, 0, 0, 1, 1), vec![7; 3]);
        assert_eq!(s.image(ImageId(1)).unwrap().pixels()[..3], [7; 3]);
    }

    fn rect(x: u32, y: u32, width: u32, height: u32) -> SourceRect {
        SourceRect {
            x,
            y,
            width,
            height,
        }
    }

    fn edits(s: &ImageShadow, since: u64) -> Option<Vec<SourceRect>> {
        let mut out = Vec::new();
        s.edits_since(ImageId(1), since, &mut out).then_some(out)
    }

    #[test]
    fn edits_since_lists_every_patch_to_the_displayed_frame_after_that_generation() {
        let mut s = ImageShadow::new();
        rgb_grid(&mut s, 1);
        let shown = generation(&s, 1);
        assert_eq!(edits(&s, shown), Some(vec![]));
        transfer(&mut s, &region(1, 1, 1, 1, 1, 1), vec![1; 3]);
        let first = generation(&s, 1);
        transfer(&mut s, &region(1, 1, 0, 2, 2, 1), vec![2; 6]);
        assert_eq!(
            edits(&s, shown),
            Some(vec![rect(1, 1, 1, 1), rect(0, 2, 2, 1)])
        );
        assert_eq!(edits(&s, first), Some(vec![rect(0, 2, 2, 1)]));
        assert_eq!(edits(&s, 0), None, "a generation the log never held");
    }

    #[test]
    fn edits_since_answers_none_across_a_whole_frame_change() {
        let mut s = ImageShadow::new();
        rgb_grid(&mut s, 1);
        transfer(&mut s, &frame_header(1, 2), vec![0; 36]);
        let base = generation(&s, 1);
        transfer(&mut s, &region(1, 1, 0, 0, 1, 1), vec![1; 3]);
        let patched = generation(&s, 1);
        s.apply_ok(&show_frame(1, 2));
        assert_eq!(edits(&s, base), None, "a frame switch");
        assert_eq!(edits(&s, patched), None);
        let switched = generation(&s, 1);
        transfer(&mut s, &region(1, 2, 0, 0, 1, 1), vec![1; 3]);
        transfer(&mut s, &frame_header(1, 2), vec![0; 36]);
        assert_eq!(edits(&s, switched), None, "a whole re-transmission");
    }

    /// The mirror refuses past the cap the store evicts at, so it may
    /// charge an image no more than the store does.
    #[test]
    fn the_mirror_charges_no_more_per_record_than_the_store() {
        use felis_grid::images::{Frame, ImageEntry};
        assert!(ENTRY_OVERHEAD <= size_of::<ImageEntry>() + size_of::<ImageId>());
        assert!(FRAME_OVERHEAD <= size_of::<Frame>());
    }

    #[test]
    fn edits_since_forgets_a_generation_whose_patches_left_the_ring() {
        let mut s = ImageShadow::new();
        rgb_grid(&mut s, 1);
        rgb_grid(&mut s, 2);
        let shown = generation(&s, 1);
        transfer(&mut s, &region(1, 1, 0, 0, 1, 1), vec![1; 3]);
        for _ in 1..EDIT_RING {
            transfer(&mut s, &region(2, 1, 0, 0, 1, 1), vec![1; 3]);
        }
        assert_eq!(edits(&s, shown), Some(vec![rect(0, 0, 1, 1)]));
        transfer(&mut s, &region(2, 1, 0, 0, 1, 1), vec![1; 3]);
        assert_eq!(edits(&s, shown), None, "another image's patch evicted it");
    }

    #[test]
    fn edits_since_does_not_follow_a_replaced_image_s_old_patches() {
        let mut s = ImageShadow::new();
        rgb_grid(&mut s, 1);
        let shown = generation(&s, 1);
        transfer(&mut s, &region(1, 1, 0, 0, 1, 1), vec![1; 3]);
        s.apply_ok(&ImageMsg::Delete { id: ImageId(1) });
        rgb_grid(&mut s, 1);
        assert_eq!(edits(&s, shown), None);
        let fresh = generation(&s, 1);
        transfer(&mut s, &region(1, 1, 1, 1, 1, 1), vec![1; 3]);
        assert_eq!(edits(&s, fresh), Some(vec![rect(1, 1, 1, 1)]));
    }

    #[test]
    fn a_region_delivering_more_than_its_rectangle_is_refused() {
        let mut s = ImageShadow::new();
        rgb_grid(&mut s, 1);
        s.apply_ok(&region(1, 1, 0, 0, 1, 1));
        assert_eq!(
            s.apply(&chunk(1, vec![0; 4])),
            Err(ImageShadowError::ChunkOverrun {
                id: 1,
                expected: 3,
                received: 4,
            })
        );
    }
}
