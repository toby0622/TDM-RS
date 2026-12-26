/-!
# TDM-RS Media Selection, Codec-Safe Muxing & DASH/HLS Bounds Formal Verification

Corresponds to `crates/tdm-extractor/src/registry.rs`, `dash.rs`, `hls.rs`, and `src-tauri/src/main.rs`.

Verified properties:
1. Tuple `(w * h, bitrate)` stream ranking is a total preorder free of `UInt32` overflow
   (with concrete `UInt32` overflow counterexample for `w * h` in `hls.rs`/`dash.rs`/`bilibili.rs`/`youtube.rs`).
2. Codec-safe container selection (`resolveSafeMuxContainer`): guarantees that the chosen
   container (`mp4` / `webm` / `mkv`) ALWAYS supports lossless `-c copy` muxing for EVERY
   `(VideoCodec, AudioCodec)` pair — proving why hardcoding `"mp4"` in `start_split_dash` fails.
3. Bounded DASH `SegmentTimeline` expansion guarantees `segments.length ≤ MAX_DASH_SEGMENTS`
   (eliminating OOM DoS from adversarial `r="999999999"`).
4. `ByteRange` inclusive-end calculation is overflow-free and length-preserving.
-/

namespace TdmFormal.MediaSelection

/-! ## 1. Overflow-Free Tuple Stream Ranking -/

def streamRank (w h bitrate : Nat) : Nat × Nat :=
  (w * h, bitrate)

def rankLe (a b : Nat × Nat) : Prop :=
  a.1 < b.1 ∨ (a.1 = b.1 ∧ a.2 ≤ b.2)

theorem rankLe_refl (a : Nat × Nat) : rankLe a a :=
  Or.inr ⟨rfl, Nat.le_refl a.2⟩

theorem rankLe_trans {a b c : Nat × Nat} (hab : rankLe a b) (hbc : rankLe b c) :
    rankLe a c := by
  rcases hab with h1 | ⟨e1, h2⟩ <;> rcases hbc with h3 | ⟨e2, h4⟩
  · exact Or.inl (by omega)
  · exact Or.inl (by omega)
  · exact Or.inl (by omega)
  · exact Or.inr ⟨by omega, by omega⟩

theorem rankLe_total (a b : Nat × Nat) : rankLe a b ∨ rankLe b a := by
  unfold rankLe; omega

theorem rankLe_resolution_priority {w1 h1 w2 h2 b1 b2 : Nat}
    (hpix : w1 * h1 < w2 * h2) :
    rankLe (streamRank w1 h1 b1) (streamRank w2 h2 b2) ∧
    ¬rankLe (streamRank w2 h2 b2) (streamRank w1 h1 b1) := by
  unfold rankLe streamRank
  constructor
  · exact Or.inl hpix
  · intro h; omega

/-- Counterexample showing `u32` multiplication `w * h` overflows for malformed/extreme dimensions:
    `65536 * 65536` wraps to `0` in `UInt32` (panicking in debug mode and ranking below 1080p in release!). -/
theorem u32_resolution_overflow_counterexample :
    let bigW : UInt32 := 65536
    let bigH : UInt32 := 65536
    let hdPixels : UInt32 := 1920 * 1080
    (bigW * bigH).toNat = 0 ∧ (bigW * bigH).toNat < hdPixels.toNat := by
  decide

/-! ## 2. Codec-Safe Lossless Mux Container Selection -/

inductive VideoCodec where
  | h264
  | hevc
  | av1
  | vp8
  | vp9
  deriving DecidableEq, Repr

inductive AudioCodec where
  | aac
  | mp3
  | opus
  | vorbis
  deriving DecidableEq, Repr

inductive Container where
  | mp4
  | webm
  | mkv
  deriving DecidableEq, Repr

/-- Standard lossless `-c copy` compatibility table for FFmpeg muxing. -/
def isMuxCompatible (c : Container) (v : VideoCodec) (a : AudioCodec) : Bool :=
  match c with
  | .mkv => true
  | .mp4 =>
    (match v with | .h264 | .hevc | .av1 => true | .vp8 | .vp9 => false) &&
    (match a with | .aac | .mp3 => true | .opus | .vorbis => false)
  | .webm =>
    (match v with | .vp8 | .vp9 | .av1 => true | .h264 | .hevc => false) &&
    (match a with | .opus | .vorbis => true | .aac | .mp3 => false)

def isWebmVideo : VideoCodec → Bool
  | .vp8 | .vp9 => true
  | _ => false

def isWebmAudio : AudioCodec → Bool
  | .opus | .vorbis => true
  | _ => false

def resolveSafeMuxContainer (preferred : Container) (v : VideoCodec) (a : AudioCodec) : Container :=
  match preferred with
  | .mkv => .mkv
  | .webm =>
    if isMuxCompatible .webm v a then .webm else .mkv
  | .mp4 =>
    if isWebmVideo v && isWebmAudio a then .webm
    else if isWebmVideo v || isWebmAudio a then .mkv
    else .mp4

/-- **Universal Mux Compatibility Theorem**: For EVERY preferred container and EVERY
    `(VideoCodec, AudioCodec)` pair, `resolveSafeMuxContainer` ALWAYS picks a container
    compatible with lossless `-c copy` muxing! -/
theorem resolveSafeMux_always_compatible (pref : Container) (v : VideoCodec) (a : AudioCodec) :
    isMuxCompatible (resolveSafeMuxContainer pref v a) v a = true := by
  cases pref <;> cases v <;> cases a <;> decide

/-- Counterexample proving why hardcoding `"mp4"` in `src-tauri/src/main.rs::start_split_dash`
    is broken for YouTube VP9+Opus and H.264+Opus combinations! -/
theorem hardcoded_mp4_incompatible_counterexample :
    isMuxCompatible .mp4 .vp9 .opus = false ∧
    isMuxCompatible .mp4 .h264 .opus = false ∧
    isMuxCompatible (resolveSafeMuxContainer .mp4 .vp9 .opus) .vp9 .opus = true ∧
    isMuxCompatible (resolveSafeMuxContainer .mp4 .h264 .opus) .h264 .opus = true := by
  decide

/-! ## 3. Bounded DASH `SegmentTimeline` Expansion (DoS / OOM Protection) -/

def MAX_DASH_SEGMENTS : Nat := 20000

structure TimelineEntry where
  tOpt : Option Nat
  d : Nat
  r : Int
  deriving Repr

def expandEntryBounded (curT budget : Nat) (e : TimelineEntry) (nextT : Option Nat) : Nat × Nat :=
  let startT := e.tOpt.getD curT
  let rawRepeats : Nat :=
    if e.r ≥ 0 then
      e.r.toNat + 1
    else
      match nextT with
      | some endT =>
        if endT > startT ∧ e.d > 0 then
          max 1 ((endT - startT + e.d - 1) / e.d)
        else 1
      | none => 1
  let capped := min rawRepeats budget
  (startT + capped * e.d, capped)

def expandTimelineCount (curT budget : Nat) : List TimelineEntry → Nat
  | [] => 0
  | e :: rest =>
    let nextT := rest.head?.bind (·.tOpt)
    let (nextCurT, count) := expandEntryBounded curT budget e nextT
    count + expandTimelineCount nextCurT (budget - count) rest

/-- **DASH OOM/DoS Impossibility Theorem**: Regardless of adversarial `r = 999_999_999` or
    `r = -1` or arbitrarily many `<S>` entries, bounded expansion NEVER emits more than
    `budget` (e.g. `MAX_DASH_SEGMENTS`) segments. -/
theorem expandTimeline_bounded (curT budget : Nat) (entries : List TimelineEntry) :
    expandTimelineCount curT budget entries ≤ budget := by
  induction entries generalizing curT budget with
  | nil => simp [expandTimelineCount]
  | cons e rest ih =>
    simp only [expandTimelineCount]
    have hle : (expandEntryBounded curT budget e (rest.head?.bind fun x => x.tOpt)).2 ≤ budget := by
      unfold expandEntryBounded
      exact Nat.min_le_right _ _
    have hrest := ih (expandEntryBounded curT budget e (rest.head?.bind fun x => x.tOpt)).1
      (budget - (expandEntryBounded curT budget e (rest.head?.bind fun x => x.tOpt)).2)
    omega

/-! ## 4. `ByteRange` Overflow-Free Inclusive End Calculation (`hls_runner.rs`) -/

def U64_MAX : Nat := 2^64 - 1

def checkedRangeEnd (offset length : Nat) : Option Nat :=
  if length = 0 then
    none
  else if offset + length - 1 ≤ U64_MAX then
    some (offset + length - 1)
  else
    none

theorem checkedRangeEnd_sound {offset length endIdx : Nat}
    (h : checkedRangeEnd offset length = some endIdx) :
    0 < length ∧ offset ≤ endIdx ∧ endIdx - offset + 1 = length ∧ endIdx ≤ U64_MAX := by
  unfold checkedRangeEnd at h
  split at h
  · cases h
  · split at h
    · simp only [Option.some.injEq] at h
      subst h
      omega
    · cases h

end TdmFormal.MediaSelection
