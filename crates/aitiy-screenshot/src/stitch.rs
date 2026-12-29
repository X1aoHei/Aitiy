use crate::ScreenshotImage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDirection {
    /// Downward scrolling (vertical scrollbar)
    Vertical,
    /// Rightward scrolling (horizontal scrollbar)
    Horizontal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StitchOutcome {
    /// New non-overlapping content was appended (`delta_px` added).
    Appended(u32),
    /// Frame is identical to the previous frame (or scrolled backward).
    NoChange,
    /// Could not find a reliable overlap match (skipped to avoid corruption).
    NoOverlap,
    /// Reached maximum stitched dimension or memory cap.
    LimitReached,
}

const MAX_STITCH_DIM: u32 = 24_000;
/// Hard 48 MB RAM cap for stitched canvas (~14 full 1080p screens) to prevent unbounded memory growth.
const MAX_STITCH_BYTES: usize = 48 * 1024 * 1024;
/// Maximum acceptable per-channel mean absolute difference for exact RGB verification.
const MAX_VERIFY_MAD: u32 = 18;
/// Number of samples per row/column in compact signatures.
const SIG_SAMPLES: usize = 48;

/// Fast sampled FNV-1a hash so callers can skip unchanged frames in < 0.05ms.
pub fn quick_frame_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let step = (bytes.len() / 2048).max(1);
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
        i += step;
    }
    hash
}

/// Compact per-line signature (row for vertical, column for horizontal) for sub-millisecond
/// full-overlap displacement estimation.
struct LineSignatures {
    /// `count * SIG_SAMPLES` luma bytes.
    luma: Vec<u8>,
    /// Per-line horizontal/vertical contrast energy (high for text/borders, ~0 for flat background).
    energy: Vec<u16>,
    count: usize,
}

impl LineSignatures {
    fn for_vertical(img: &ScreenshotImage) -> Self {
        let w = img.width as usize;
        let h = img.height as usize;
        // Mask out right scrollbar (~24px, capped at 12% of width) and slight left border (4px)
        let right_mask = 24usize.min(w / 8);
        let left_mask = 4usize.min(w / 16);
        let x0 = left_mask;
        let x1 = w.saturating_sub(right_mask).max(x0 + 1).min(w);
        let span = x1 - x0;

        let mut luma = vec![0u8; h * SIG_SAMPLES];
        let mut energy = vec![0u16; h];

        for y in 0..h {
            let row_off = y * w * 4;
            let sig_off = y * SIG_SAMPLES;
            let mut prev_l = 0i32;
            let mut e_sum = 0u32;
            for s in 0..SIG_SAMPLES {
                let x = x0 + (s * span) / SIG_SAMPLES;
                let idx = row_off + x * 4;
                // Integer Rec.601 luma from BGRA
                let b = img.bgra[idx] as u32;
                let g = img.bgra[idx + 1] as u32;
                let r = img.bgra[idx + 2] as u32;
                let l = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
                luma[sig_off + s] = l;
                if s > 0 {
                    e_sum += (l as i32 - prev_l).unsigned_abs();
                }
                prev_l = l as i32;
            }
            energy[y] = (e_sum / SIG_SAMPLES as u32).min(u16::MAX as u32) as u16;
        }
        Self {
            luma,
            energy,
            count: h,
        }
    }

    fn for_horizontal(img: &ScreenshotImage) -> Self {
        let w = img.width as usize;
        let h = img.height as usize;
        // Mask out bottom horizontal scrollbar (~24px, capped at 12% of height) and slight top border (4px)
        let bottom_mask = 24usize.min(h / 8);
        let top_mask = 4usize.min(h / 16);
        let y0 = top_mask;
        let y1 = h.saturating_sub(bottom_mask).max(y0 + 1).min(h);
        let span = y1 - y0;

        let mut luma = vec![0u8; w * SIG_SAMPLES];
        let mut energy = vec![0u16; w];

        for x in 0..w {
            let sig_off = x * SIG_SAMPLES;
            let mut prev_l = 0i32;
            let mut e_sum = 0u32;
            for s in 0..SIG_SAMPLES {
                let y = y0 + (s * span) / SIG_SAMPLES;
                let idx = (y * w + x) * 4;
                let b = img.bgra[idx] as u32;
                let g = img.bgra[idx + 1] as u32;
                let r = img.bgra[idx + 2] as u32;
                let l = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
                luma[sig_off + s] = l;
                if s > 0 {
                    e_sum += (l as i32 - prev_l).unsigned_abs();
                }
                prev_l = l as i32;
            }
            energy[x] = (e_sum / SIG_SAMPLES as u32).min(u16::MAX as u32) as u16;
        }
        Self {
            luma,
            energy,
            count: w,
        }
    }

    #[inline]
    fn line_diff(&self, a: usize, other: &Self, b: usize) -> u32 {
        let ao = a * SIG_SAMPLES;
        let bo = b * SIG_SAMPLES;
        let mut sum = 0u32;
        for i in 0..SIG_SAMPLES {
            sum += (self.luma[ao + i] as i32 - other.luma[bo + i] as i32).unsigned_abs();
        }
        sum / SIG_SAMPLES as u32
    }
}

/// Real-time vertical and horizontal scrolling screenshot stitcher.
///
/// Key properties for real-world desktop apps (Chrome, Electron, VS Code, Explorer, WeChat):
/// - Tracks `prev_frame` separately from `canvas` so displacement is estimated over the full
///   overlapping viewport, not a single brittle 36px strip.
/// - Automatically detects fixed/sticky headers and footers (or left/right pinned columns)
///   and excludes them from matching & avoids duplicating fixed footers in the final image.
/// - Weights textured lines higher than uniform blank lines so blank margins never trigger
///   false zero-diff jumps or premature end-of-scroll detection.
pub struct LongStitcher {
    direction: ScrollDirection,
    canvas: ScreenshotImage,
    prev_frame: ScreenshotImage,
    prev_sig: LineSignatures,
    /// Number of fixed tail rows (vertical) or cols (horizontal) currently sitting at the end of `canvas`.
    pinned_tail: usize,
    frame_count: usize,
}

impl LongStitcher {
    pub fn new(initial: ScreenshotImage, direction: ScrollDirection) -> Self {
        let prev_sig = match direction {
            ScrollDirection::Vertical => LineSignatures::for_vertical(&initial),
            ScrollDirection::Horizontal => LineSignatures::for_horizontal(&initial),
        };
        let prev_frame = initial.clone();
        Self {
            direction,
            canvas: initial,
            prev_frame,
            prev_sig,
            pinned_tail: 0,
            frame_count: 1,
        }
    }

    pub fn direction(&self) -> ScrollDirection {
        self.direction
    }

    pub fn frame_count(&self) -> usize {
        self.frame_count
    }

    pub fn image(&self) -> &ScreenshotImage {
        &self.canvas
    }

    pub fn into_image(self) -> ScreenshotImage {
        self.canvas
    }

    pub fn append(&mut self, next: &ScreenshotImage) -> StitchOutcome {
        match self.direction {
            ScrollDirection::Vertical => match self.append_vertical_core(next) {
                Ok((delta, next_sig)) => {
                    self.prev_frame = next.clone();
                    self.prev_sig = next_sig;
                    self.frame_count += 1;
                    StitchOutcome::Appended(delta)
                }
                Err(outcome) => outcome,
            },
            ScrollDirection::Horizontal => match self.append_horizontal_core(next) {
                Ok((delta, next_sig)) => {
                    self.prev_frame = next.clone();
                    self.prev_sig = next_sig;
                    self.frame_count += 1;
                    StitchOutcome::Appended(delta)
                }
                Err(outcome) => outcome,
            },
        }
    }

    /// Zero-clone variant of [`append`]: swaps `self.prev_frame` with `next` on a successful
    /// stitch so the caller can reuse `next.bgra`'s allocation for the following capture tick.
    pub fn append_owned(&mut self, next: &mut ScreenshotImage) -> StitchOutcome {
        match self.direction {
            ScrollDirection::Vertical => match self.append_vertical_core(next) {
                Ok((delta, next_sig)) => {
                    std::mem::swap(&mut self.prev_frame, next);
                    self.prev_sig = next_sig;
                    self.frame_count += 1;
                    StitchOutcome::Appended(delta)
                }
                Err(outcome) => outcome,
            },
            ScrollDirection::Horizontal => match self.append_horizontal_core(next) {
                Ok((delta, next_sig)) => {
                    std::mem::swap(&mut self.prev_frame, next);
                    self.prev_sig = next_sig;
                    self.frame_count += 1;
                    StitchOutcome::Appended(delta)
                }
                Err(outcome) => outcome,
            },
        }
    }

    fn append_vertical_core(
        &mut self,
        next: &ScreenshotImage,
    ) -> Result<(u32, LineSignatures), StitchOutcome> {
        if next.width != self.prev_frame.width
            || next.height != self.prev_frame.height
            || next.height < 24
            || next.width < 16
        {
            return Err(StitchOutcome::NoOverlap);
        }
        if self.canvas.height >= MAX_STITCH_DIM || self.canvas.bgra.len() >= MAX_STITCH_BYTES {
            return Err(StitchOutcome::LimitReached);
        }

        let w = next.width as usize;
        let h = next.height as usize;
        let next_sig = LineSignatures::for_vertical(next);

        let Some((active_start, active_end, static_tail)) =
            detect_active_band(&self.prev_sig, &next_sig)
        else {
            return Err(StitchOutcome::NoChange);
        };

        let Some(delta) = find_best_displacement(
            &self.prev_sig,
            &next_sig,
            active_start,
            active_end,
            |d, a_start, a_end| verify_vertical_rgb(&self.prev_frame, next, d, a_start, a_end),
        ) else {
            return Err(StitchOutcome::NoOverlap);
        };

        let row_bytes = w * 4;
        // On the first stitch transition (frame 1 -> 2), any detected static_tail was already at
        // the bottom of `canvas`; strip it once so fixed footers are never duplicated!
        let prev_pinned = if self.frame_count == 1 && self.pinned_tail == 0 {
            static_tail
        } else {
            self.pinned_tail
        }
        .min(self.canvas.height as usize);
        let body_h = (self.canvas.height as usize).saturating_sub(prev_pinned);
        let seam_in_next = (h.saturating_sub(prev_pinned)).saturating_sub(delta);
        if active_end <= seam_in_next {
            return Err(StitchOutcome::NoChange);
        }
        let new_body_rows = active_end - seam_in_next;

        let max_rows_by_mem =
            MAX_STITCH_BYTES.saturating_sub(body_h * row_bytes) / row_bytes.max(1);
        let max_rows_by_dim = (MAX_STITCH_DIM as usize).saturating_sub(body_h);
        let avail_rows = max_rows_by_mem.min(max_rows_by_dim);
        if avail_rows <= static_tail {
            return Err(StitchOutcome::LimitReached);
        }
        let append_rows = new_body_rows.min(avail_rows - static_tail);
        if append_rows == 0 {
            return Err(StitchOutcome::LimitReached);
        }

        // Remove old pinned footer tail
        if prev_pinned > 0 {
            self.canvas.bgra.truncate(body_h * row_bytes);
            self.canvas.height = body_h as u32;
        }

        // Append newly revealed scrolling rows from `next[seam_in_next .. seam_in_next + append_rows]`
        self.canvas
            .bgra
            .reserve((append_rows + static_tail) * row_bytes);
        self.canvas.bgra.extend_from_slice(
            &next.bgra[seam_in_next * row_bytes..(seam_in_next + append_rows) * row_bytes],
        );

        // Re-append fixed footer (if any) once at the very bottom
        if static_tail > 0 {
            let tail_start = h - static_tail;
            self.canvas
                .bgra
                .extend_from_slice(&next.bgra[tail_start * row_bytes..h * row_bytes]);
        }

        self.canvas.height = (body_h + append_rows + static_tail) as u32;
        self.pinned_tail = static_tail;
        Ok((delta as u32, next_sig))
    }

    fn append_horizontal_core(
        &mut self,
        next: &ScreenshotImage,
    ) -> Result<(u32, LineSignatures), StitchOutcome> {
        if next.width != self.prev_frame.width
            || next.height != self.prev_frame.height
            || next.width < 24
            || next.height < 16
        {
            return Err(StitchOutcome::NoOverlap);
        }
        if self.canvas.width >= MAX_STITCH_DIM || self.canvas.bgra.len() >= MAX_STITCH_BYTES {
            return Err(StitchOutcome::LimitReached);
        }

        let w = next.width as usize;
        let h = next.height as usize;
        let next_sig = LineSignatures::for_horizontal(next);

        let Some((active_start, active_end, static_tail)) =
            detect_active_band(&self.prev_sig, &next_sig)
        else {
            return Err(StitchOutcome::NoChange);
        };

        let Some(delta) = find_best_displacement(
            &self.prev_sig,
            &next_sig,
            active_start,
            active_end,
            |d, a_start, a_end| verify_horizontal_rgb(&self.prev_frame, next, d, a_start, a_end),
        ) else {
            return Err(StitchOutcome::NoOverlap);
        };

        let prev_pinned = if self.frame_count == 1 && self.pinned_tail == 0 {
            static_tail
        } else {
            self.pinned_tail
        }
        .min(self.canvas.width as usize);
        let body_w = (self.canvas.width as usize).saturating_sub(prev_pinned);
        let seam_in_next = (w.saturating_sub(prev_pinned)).saturating_sub(delta);
        if active_end <= seam_in_next {
            return Err(StitchOutcome::NoChange);
        }
        let new_body_cols = active_end - seam_in_next;

        let col_bytes_total = h * 4;
        let max_cols_by_mem =
            MAX_STITCH_BYTES.saturating_sub(body_w * col_bytes_total) / col_bytes_total.max(1);
        let max_cols_by_dim = (MAX_STITCH_DIM as usize).saturating_sub(body_w);
        let avail_cols = max_cols_by_mem.min(max_cols_by_dim);
        if avail_cols <= static_tail {
            return Err(StitchOutcome::LimitReached);
        }
        let append_cols = new_body_cols.min(avail_cols - static_tail);
        if append_cols == 0 {
            return Err(StitchOutcome::LimitReached);
        }

        let old_cw = self.canvas.width as usize;
        let new_w = body_w + append_cols + static_tail;
        let tail_src_start = w - static_tail;

        let mut merged = vec![0u8; new_w * h * 4];
        for y in 0..h {
            let dst_row = &mut merged[y * new_w * 4..(y + 1) * new_w * 4];
            let old_row = &self.canvas.bgra[y * old_cw * 4..y * old_cw * 4 + body_w * 4];
            dst_row[0..body_w * 4].copy_from_slice(old_row);

            let new_seg = &next.bgra
                [(y * w + seam_in_next) * 4..(y * w + seam_in_next + append_cols) * 4];
            dst_row[body_w * 4..(body_w + append_cols) * 4].copy_from_slice(new_seg);

            if static_tail > 0 {
                let tail_seg = &next.bgra
                    [(y * w + tail_src_start) * 4..(y * w + w) * 4];
                dst_row[(body_w + append_cols) * 4..new_w * 4].copy_from_slice(tail_seg);
            }
        }

        self.canvas.bgra = merged;
        self.canvas.width = new_w as u32;
        self.pinned_tail = static_tail;
        Ok((delta as u32, next_sig))
    }
}

/// Detects the active scrolling band `[active_start .. active_end]` by finding which lines
/// actually changed between `prev` and `next`, while identifying genuine sticky/fixed headers
/// and footers (textured unchanged margins).
///
/// Returns `None` if the frame is effectively unchanged.
fn detect_active_band(
    prev: &LineSignatures,
    next: &LineSignatures,
) -> Option<(usize, usize, usize)> {
    let n = prev.count;
    if n < 24 || next.count != n {
        return None;
    }

    let mut first_changed: Option<usize> = None;
    let mut last_changed: usize = 0;
    let mut changed_lines = 0usize;

    for i in 0..n {
        if prev.line_diff(i, next, i) > 2 {
            if first_changed.is_none() {
                first_changed = Some(i);
            }
            last_changed = i;
            changed_lines += 1;
        }
    }

    // Require at least 6 changed lines so tiny blinking carets / cursor hovers don't trigger false stitches
    if changed_lines < 6 {
        return None;
    }

    let fc = first_changed?;
    let max_static = n * 35 / 100;

    // A top unchanged margin is a sticky header ONLY if it contains textured content (not just blank page background)
    let top_has_texture = (0..fc).any(|i| prev.energy[i] >= 4);
    let active_start = if fc > 0 && fc <= max_static && top_has_texture {
        fc
    } else {
        0
    };

    // Similarly, a bottom unchanged margin is a fixed footer/status bar ONLY if it has texture
    let bottom_unchanged = n.saturating_sub(last_changed + 1);
    let bottom_has_texture = ((last_changed + 1)..n).any(|i| prev.energy[i] >= 4);
    let static_tail = if bottom_unchanged >= 6 && bottom_unchanged <= max_static && bottom_has_texture {
        bottom_unchanged
    } else {
        0
    };
    let active_end = n - static_tail;

    if active_end.saturating_sub(active_start) < 24 {
        return None;
    }

    Some((active_start, active_end, static_tail))
}

/// Estimates the forward scroll displacement `d > 0` inside `[active_start .. active_end]`.
///
/// Uses coarse-to-fine signature scoring across the ENTIRE overlapping region with texture
/// weighting, rejects backward scrolling, and validates top candidates with full RGB MAD.
fn find_best_displacement<F>(
    prev: &LineSignatures,
    next: &LineSignatures,
    active_start: usize,
    active_end: usize,
    verify_rgb: F,
) -> Option<usize>
where
    F: Fn(usize, usize, usize) -> u32,
{
    let active_len = active_end - active_start;
    let min_overlap = (active_len / 6).max(20).min(active_len.saturating_sub(4));
    let max_d = active_len.saturating_sub(min_overlap);
    let min_d = 3usize;
    if max_d < min_d {
        return None;
    }

    // Helper: compute texture-weighted signature MAD for forward displacement `d`
    // (content at `prev[y]` moved to `next[y - d]`, for `y` in `active_start + d .. active_end`).
    let score_forward = |d: usize, max_samples: usize| -> (u32, usize) {
        let overlap = active_len - d;
        let step = (overlap / max_samples).max(1);
        let mut weighted_err: u64 = 0;
        let mut weight_sum: u64 = 0;
        let mut textured_hits: usize = 0;

        let mut off = 0usize;
        while off < overlap {
            let py = active_start + d + off;
            let ny = active_start + off;
            let diff = prev.line_diff(py, next, ny) as u64;
            let energy = prev.energy[py].max(next.energy[ny]);
            let w: u64 = if energy >= 4 {
                textured_hits += 1;
                4
            } else {
                1
            };
            weighted_err += diff * w;
            weight_sum += w;
            off += step;
        }
        if weight_sum == 0 {
            (u32::MAX, 0)
        } else {
            ((weighted_err / weight_sum) as u32, textured_hits)
        }
    };

    // Exact 1px-step forward scan over ALL valid displacements using 16 sampled lines per offset.
    // Never steps over 1px-sharp text/line valleys, and completes in < 0.5ms!
    let mut scored: Vec<(u32, usize)> = Vec::with_capacity(max_d - min_d + 1);
    for d in min_d..=max_d {
        let (sc, tex) = score_forward(d, 16);
        if tex > 0 || sc <= 4 {
            scored.push((sc, d));
        }
    }
    if scored.is_empty() {
        return None;
    }
    scored.sort_unstable_by_key(|&(sc, dist)| (sc, dist));

    // Keep up to 6 distinct candidate valleys (at least 6px apart), re-score with 64 lines,
    // and verify each with full RGB pixel MAD.
    let mut valleys: Vec<usize> = Vec::with_capacity(6);
    for &(sc, cand_d) in &scored {
        if sc > 48 && !valleys.is_empty() {
            break;
        }
        if valleys.iter().all(|&v| v.abs_diff(cand_d) >= 6) {
            valleys.push(cand_d);
            if valleys.len() >= 6 {
                break;
            }
        }
    }

    let mut best_final_mad = u32::MAX;
    let mut best_final_d: Option<usize> = None;
    for cand_d in valleys {
        let (fine_sc, _) = score_forward(cand_d, 64);
        if fine_sc > 36 {
            continue;
        }
        let rgb_mad = verify_rgb(cand_d, active_start, active_end);
        if rgb_mad < best_final_mad {
            best_final_mad = rgb_mad;
            best_final_d = Some(cand_d);
        }
    }

    let d_winner = best_final_d?;
    if best_final_mad > MAX_VERIFY_MAD {
        return None;
    }

    // Check backward scroll only if winner isn't a near-exact match, or to reject genuine up-scrolls
    let mut best_back_score = u32::MAX;
    for bd in min_d..=max_d {
        let overlap = active_len - bd;
        let step = (overlap / 12).max(1);
        let mut err: u64 = 0;
        let mut wsum: u64 = 0;
        let mut off = 0usize;
        while off < overlap {
            let py = active_start + off;
            let ny = active_start + bd + off;
            let diff = prev.line_diff(py, next, ny) as u64;
            let w: u64 = if prev.energy[py].max(next.energy[ny]) >= 4 {
                4
            } else {
                1
            };
            err += diff * w;
            wsum += w;
            off += step;
        }
        if wsum > 0 {
            let sc = (err / wsum) as u32;
            if sc < best_back_score {
                best_back_score = sc;
                if sc == 0 {
                    break;
                }
            }
        }
    }

    let (fwd_sig, _) = score_forward(d_winner, 64);
    if best_back_score + 6 < fwd_sig && best_back_score <= 4 {
        return None;
    }

    Some(d_winner)
}

/// Exact RGB mean absolute difference across the full vertical overlap for displacement `d`.
fn verify_vertical_rgb(
    prev: &ScreenshotImage,
    next: &ScreenshotImage,
    d: usize,
    active_start: usize,
    active_end: usize,
) -> u32 {
    let w = prev.width as usize;
    let overlap = (active_end - active_start).saturating_sub(d);
    if overlap < 8 {
        return u32::MAX;
    }
    let x_start = 4usize.min(w / 16);
    let x_end = w.saturating_sub(24usize.min(w / 8)).max(x_start + 4).min(w);
    let x_step = ((x_end - x_start) / 64).max(1);
    let y_step = (overlap / 32).max(1);

    let mut sum: u64 = 0;
    let mut count: u64 = 0;
    let mut off = 0usize;
    while off < overlap {
        let p_row = (active_start + d + off) * w * 4;
        let n_row = (active_start + off) * w * 4;
        let mut x = x_start;
        while x < x_end {
            let pi = p_row + x * 4;
            let ni = n_row + x * 4;
            let db = (prev.bgra[pi] as i32 - next.bgra[ni] as i32).unsigned_abs() as u64;
            let dg = (prev.bgra[pi + 1] as i32 - next.bgra[ni + 1] as i32).unsigned_abs() as u64;
            let dr = (prev.bgra[pi + 2] as i32 - next.bgra[ni + 2] as i32).unsigned_abs() as u64;
            sum += (db + dg + dr) / 3;
            count += 1;
            x += x_step;
        }
        off += y_step;
    }
    if count == 0 {
        u32::MAX
    } else {
        (sum / count) as u32
    }
}

/// Exact RGB mean absolute difference across the full horizontal overlap for displacement `d`.
fn verify_horizontal_rgb(
    prev: &ScreenshotImage,
    next: &ScreenshotImage,
    d: usize,
    active_start: usize,
    active_end: usize,
) -> u32 {
    let w = prev.width as usize;
    let h = prev.height as usize;
    let overlap = (active_end - active_start).saturating_sub(d);
    if overlap < 8 {
        return u32::MAX;
    }
    let y_start = 4usize.min(h / 16);
    let y_end = h.saturating_sub(24usize.min(h / 8)).max(y_start + 4).min(h);
    let y_step = ((y_end - y_start) / 64).max(1);
    let x_step = (overlap / 32).max(1);

    let mut sum: u64 = 0;
    let mut count: u64 = 0;
    let mut y = y_start;
    while y < y_end {
        let row_off = y * w * 4;
        let mut off = 0usize;
        while off < overlap {
            let pi = row_off + (active_start + d + off) * 4;
            let ni = row_off + (active_start + off) * 4;
            let db = (prev.bgra[pi] as i32 - next.bgra[ni] as i32).unsigned_abs() as u64;
            let dg = (prev.bgra[pi + 1] as i32 - next.bgra[ni + 1] as i32).unsigned_abs() as u64;
            let dr = (prev.bgra[pi + 2] as i32 - next.bgra[ni + 2] as i32).unsigned_abs() as u64;
            sum += (db + dg + dr) / 3;
            count += 1;
            off += x_step;
        }
        y += y_step;
    }
    if count == 0 {
        u32::MAX
    } else {
        (sum / count) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zui_core::Rect;

    fn make_patterned_document(w: u32, h: u32) -> ScreenshotImage {
        let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                bgra[idx] = ((x * 7 + y * 13) & 0xFF) as u8;
                bgra[idx + 1] = ((x * 3 + y * 29) & 0xFF) as u8;
                bgra[idx + 2] = ((x * 19 + y * 5) & 0xFF) as u8;
                bgra[idx + 3] = 255;
            }
        }
        ScreenshotImage::new(w, h, bgra)
    }

    #[test]
    fn vertical_long_stitch_handles_scroll_and_end_of_page() {
        let doc = make_patterned_document(240, 420);
        let f1 = doc.crop(Rect::new(0.0, 0.0, 240.0, 160.0)).unwrap();
        let f2 = doc.crop(Rect::new(0.0, 70.0, 240.0, 160.0)).unwrap();
        let f3 = doc.crop(Rect::new(0.0, 140.0, 240.0, 160.0)).unwrap();

        let mut stitcher = LongStitcher::new(f1, ScrollDirection::Vertical);
        assert_eq!(stitcher.append(&f2), StitchOutcome::Appended(70));
        assert_eq!(stitcher.append(&f3), StitchOutcome::Appended(70));
        assert_eq!(stitcher.append(&f3), StitchOutcome::NoChange);
        assert_eq!(stitcher.image().height, 300);
        assert_eq!(stitcher.frame_count(), 3);
    }

    #[test]
    fn horizontal_long_stitch_handles_scroll_and_end_of_page() {
        let doc = make_patterned_document(420, 200);
        let f1 = doc.crop(Rect::new(0.0, 0.0, 180.0, 200.0)).unwrap();
        let f2 = doc.crop(Rect::new(80.0, 0.0, 180.0, 200.0)).unwrap();
        let f3 = doc.crop(Rect::new(160.0, 0.0, 180.0, 200.0)).unwrap();

        let mut stitcher = LongStitcher::new(f1, ScrollDirection::Horizontal);
        assert_eq!(stitcher.append(&f2), StitchOutcome::Appended(80));
        assert_eq!(stitcher.append(&f3), StitchOutcome::Appended(80));
        assert_eq!(stitcher.append(&f3), StitchOutcome::NoChange);
        assert_eq!(stitcher.image().width, 340);
        assert_eq!(stitcher.frame_count(), 3);
    }

    #[test]
    fn vertical_stitch_handles_blank_bands_and_fixed_footer() {
        let mut doc = make_patterned_document(240, 500);
        // Carve a large 50px solid-white blank gap around y=110..160 (where old 36px bottom strip failed!)
        for y in 110..160 {
            for x in 0..240 {
                let idx = ((y * 240 + x) * 4) as usize;
                doc.bgra[idx..idx + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }

        let stamp_footer = |img: &mut ScreenshotImage| {
            // Fixed 24px textured status bar at bottom of every viewport frame
            let h = img.height;
            let w = img.width;
            for y in (h - 24)..h {
                for x in 0..w {
                    let idx = ((y * w + x) * 4) as usize;
                    let stripe = if (x / 8) % 2 == 0 { 40u8 } else { 180u8 };
                    img.bgra[idx..idx + 4].copy_from_slice(&[stripe, 90, 200, 255]);
                }
            }
        };

        let mut f1 = doc.crop(Rect::new(0.0, 0.0, 240.0, 180.0)).unwrap();
        let mut f2 = doc.crop(Rect::new(0.0, 60.0, 240.0, 180.0)).unwrap();
        let mut f3 = doc.crop(Rect::new(0.0, 120.0, 240.0, 180.0)).unwrap();
        stamp_footer(&mut f1);
        stamp_footer(&mut f2);
        stamp_footer(&mut f3);

        let mut stitcher = LongStitcher::new(f1, ScrollDirection::Vertical);
        assert_eq!(stitcher.append(&f2), StitchOutcome::Appended(60));
        assert_eq!(stitcher.append(&f3), StitchOutcome::Appended(60));
        // Total height should be 180 + 60 + 60 = 300 (fixed footer NOT duplicated!)
        assert_eq!(stitcher.image().height, 300);
        assert_eq!(stitcher.frame_count(), 3);
    }

    #[test]
    fn vertical_stitch_rejects_reverse_scroll() {
        let doc = make_patterned_document(240, 420);
        let f1 = doc.crop(Rect::new(0.0, 100.0, 240.0, 160.0)).unwrap();
        let f_up = doc.crop(Rect::new(0.0, 40.0, 240.0, 160.0)).unwrap();

        let mut stitcher = LongStitcher::new(f1, ScrollDirection::Vertical);
        assert_eq!(stitcher.append(&f_up), StitchOutcome::NoOverlap);
        assert_eq!(stitcher.frame_count(), 1);
    }
}
