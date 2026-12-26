/-!
# TDM-RS Security Boundary Formal Verification

Corresponds to:
- `crates/tdm-engine/src/sparse_file.rs` (`sanitize_filename`)
- `src-tauri/src/rpc_server.rs` (`verify_and_strip_secret`, `is_valid_local_host`,
  `validate_cors_origin`, `resolve_output_dir`, `validate_rpc_dir_param`)
- `src-tauri/src/main.rs` (`open_task_folder`)
- `crates/tdm-extractor/src/sites/cloud_drives.rs` (`detect_cloud_provider` domain boundaries)
- `extension/background.js` (cookie origin isolation)

Verified properties:
1. Windows filename sanitization satisfies all 5 invariants for EVERY input:
   non-empty, bounded length (`≤ 180`), no forbidden/control chars, no trailing `.` or `' '`,
   and never a Windows reserved device name (even after truncation!).
2. Path sandbox containment (`resolveOutputDir`) and normalized subpath checking
   (with counterexample for naive lexical `startsWith` allowing `..` escape).
3. RPC secret verification (empty secret always rejects; exact `"token:" ++ secret` iff),
   localhost DNS-rebinding `Host` check, and universal CORS policy blocking ALL `http://` & `https://` origins.
4. Domain suffix matching (`hostMatchesDomain`) blocking lookalike domains like `evilbaidu.com`,
   and extension cookie collection isolation preventing cross-origin referrer cookie exfiltration.
-/

namespace TdmFormal.Security

/-! ## 1. Windows Filename Sanitization Completeness (`sparse_file.rs`) -/

def MAX_FILENAME_CHARS : Nat := 180

def isForbiddenChar (c : Char) : Bool :=
  c.toNat < 0x20 ||
  c == '<' || c == '>' || c == ':' || c == '"' ||
  c == '/' || c == '\\' || c == '|' || c == '?' || c == '*'

def RESERVED_WIN_NAMES : List (List Char) :=
  [ "CON", "CONIN$", "CONOUT$", "CLOCK$", "PRN", "AUX", "NUL",
    "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
    "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9" ].map String.toList

def isReservedStem (chars : List Char) : Bool :=
  let stemUpper := (chars.takeWhile (· != '.')).map Char.toUpper
  RESERVED_WIN_NAMES.contains stemUpper

def trimEndDotSpace (cs : List Char) : List Char :=
  (cs.reverse.dropWhile (fun c => c == '.' || c == ' ')).reverse

def trimStartSpace (cs : List Char) : List Char :=
  cs.dropWhile (fun c => c == ' ' || c == '\t' || c == '\n' || c == '\r')

def replaceForbidden (cs : List Char) : List Char :=
  cs.map (fun c => if isForbiddenChar c then '_' else c)

def truncateClean (raw : List Char) : List Char :=
  trimEndDotSpace ((trimEndDotSpace (trimStartSpace (replaceForbidden raw))).take (MAX_FILENAME_CHARS - 1))

/-- Fixed `sanitizeFilename` modeled on `List Char`:
    1. Replace forbidden/control chars with `_`.
    2. Trim leading whitespace and trailing `.` / `' '`.
    3. Truncate to `≤ MAX_FILENAME_CHARS - 1` and re-trim trailing `.` / `' '` AFTER truncation!
    4. Re-check empty and Windows reserved stem AFTER truncation! -/
def sanitizeChars (raw : List Char) : List Char :=
  if (truncateClean raw).isEmpty then
    "download.bin".toList
  else if isReservedStem (truncateClean raw) then
    '_' :: truncateClean raw
  else
    truncateClean raw

private theorem dropWhile_subset {α : Type} (p : α → Bool) (xs : List α) :
    ∀ x ∈ xs.dropWhile p, x ∈ xs := by
  induction xs with
  | nil => intro x hx; simp at hx
  | cons a rest ih =>
    intro x hx
    simp only [List.dropWhile] at hx
    split at hx
    · exact List.mem_cons_of_mem a (ih x hx)
    · exact hx

private theorem take_subset {α : Type} (n : Nat) (xs : List α) :
    ∀ x ∈ xs.take n, x ∈ xs := by
  induction xs generalizing n with
  | nil => intro x hx; simp at hx
  | cons a rest ih =>
    cases n with
    | zero => intro x hx; simp at hx
    | succ k =>
      intro x hx
      simp only [List.take, List.mem_cons] at hx
      rcases hx with rfl | hm
      · exact List.mem_cons_self ..
      · exact List.mem_cons_of_mem a (ih k x hm)

private theorem dropWhile_length_le {α : Type} (p : α → Bool) (xs : List α) :
    (xs.dropWhile p).length ≤ xs.length := by
  induction xs with
  | nil => simp
  | cons a rest ih =>
    simp only [List.dropWhile]
    split
    · simp only [List.length_cons]; omega
    · exact Nat.le_refl _

private theorem trimEndDotSpace_subset (cs : List Char) :
    ∀ c ∈ trimEndDotSpace cs, c ∈ cs := by
  intro c hc
  unfold trimEndDotSpace at hc
  rw [List.mem_reverse] at hc
  have h2 := dropWhile_subset _ _ c hc
  rwa [List.mem_reverse] at h2

private theorem trimEndDotSpace_length_le (cs : List Char) :
    (trimEndDotSpace cs).length ≤ cs.length := by
  unfold trimEndDotSpace
  rw [List.length_reverse]
  calc
    (cs.reverse.dropWhile _).length ≤ cs.reverse.length := dropWhile_length_le _ _
    _ = cs.length := List.length_reverse

private theorem dropWhile_head_false {α : Type} (p : α → Bool) (xs : List α) (a : α) (rest : List α)
    (h : xs.dropWhile p = a :: rest) : p a = false := by
  induction xs with
  | nil => simp [List.dropWhile] at h
  | cons x tl ih =>
    simp only [List.dropWhile] at h
    cases hpx : p x
    · simp only [hpx, List.cons.injEq] at h
      rcases h with ⟨rfl, _⟩
      exact hpx
    · simp only [hpx] at h
      exact ih h

private theorem trimEndDotSpace_last_safe (cs : List Char) (c : Char)
    (hlast : (trimEndDotSpace cs).getLast? = some c) :
    c ≠ '.' ∧ c ≠ ' ' := by
  unfold trimEndDotSpace at hlast
  cases hdw : cs.reverse.dropWhile (fun x => x == '.' || x == ' ') with
  | nil => simp [hdw] at hlast
  | cons hd tl =>
    rw [hdw] at hlast
    simp only [List.getLast?_reverse, List.head?_cons, Option.some.injEq] at hlast
    subst hlast
    have hf := dropWhile_head_false _ _ _ _ hdw
    simp only [Bool.or_eq_false_iff, beq_eq_false_iff_ne] at hf
    exact hf

/-- Invariant 1: Output is NEVER empty. -/
theorem sanitize_nonempty (raw : List Char) : 0 < (sanitizeChars raw).length := by
  unfold sanitizeChars
  split
  · decide
  · rename_i hne
    split
    · simp
    · cases h : truncateClean raw with
      | nil => simp [h] at hne
      | cons _ _ => simp

/-- Invariant 2: Output length is ALWAYS `≤ MAX_FILENAME_CHARS` (180). -/
theorem sanitize_length_bounded (raw : List Char) :
    (sanitizeChars raw).length ≤ MAX_FILENAME_CHARS := by
  have hlen : (truncateClean raw).length ≤ MAX_FILENAME_CHARS - 1 := by
    unfold truncateClean
    calc
      _ ≤ ((trimEndDotSpace (trimStartSpace (replaceForbidden raw))).take (MAX_FILENAME_CHARS - 1)).length :=
        trimEndDotSpace_length_le _
      _ ≤ MAX_FILENAME_CHARS - 1 := List.length_take_le _ _
  unfold sanitizeChars
  split
  · decide
  · split
    · simp only [List.length_cons]; unfold MAX_FILENAME_CHARS at *; omega
    · unfold MAX_FILENAME_CHARS at *; omega

/-- Invariant 3: Output NEVER contains forbidden Windows path chars or control chars `< 0x20`. -/
theorem sanitize_no_forbidden (raw : List Char) :
    ∀ c ∈ sanitizeChars raw, isForbiddenChar c = false := by
  have hrep : ∀ c ∈ replaceForbidden raw, isForbiddenChar c = false := by
    intro c hc
    unfold replaceForbidden at hc
    rw [List.mem_map] at hc
    rcases hc with ⟨x, _, rfl⟩
    cases hfx : isForbiddenChar x
    · simp [hfx]
    · simp [isForbiddenChar]
  have htrunc : ∀ c ∈ truncateClean raw, isForbiddenChar c = false := by
    intro c hc
    unfold truncateClean at hc
    have h1 := trimEndDotSpace_subset _ c hc
    have h2 := take_subset _ _ c h1
    have h3 := trimEndDotSpace_subset _ c h2
    have h4 := dropWhile_subset _ _ c h3
    exact hrep c h4
  unfold sanitizeChars
  split
  · intro c hc
    have : c ∈ "download.bin".toList := hc
    revert c this; decide
  · split
    · intro c hc
      simp only [List.mem_cons] at hc
      rcases hc with rfl | hm
      · decide
      · exact htrunc c hm
    · exact htrunc

/-- Invariant 4: Output NEVER ends with `.` or `' '` (NTFS trailing-dot/space vulnerability). -/
theorem sanitize_no_trailing_dot_or_space (raw : List Char) (c : Char)
    (hlast : (sanitizeChars raw).getLast? = some c) :
    c ≠ '.' ∧ c ≠ ' ' := by
  unfold sanitizeChars at hlast
  split at hlast
  · revert c hlast; decide
  · rename_i hne
    split at hlast
    · cases ht : truncateClean raw with
      | nil => simp [ht] at hne
      | cons hd tl =>
        rw [ht] at hlast
        have hgl : (hd :: tl).getLast? = some c := by simpa [List.getLast?_cons] using hlast
        rw [← ht] at hgl
        exact trimEndDotSpace_last_safe _ c hgl
    · exact trimEndDotSpace_last_safe _ c hlast

/-- Invariant 5: Output stem is NEVER a Windows reserved device name (even after truncation!). -/
theorem sanitize_not_reserved (raw : List Char) :
    isReservedStem (sanitizeChars raw) = false := by
  unfold sanitizeChars
  split
  · decide
  · split
    · unfold isReservedStem
      have hdot : ('_' != '.') = true := by decide
      simp only [List.takeWhile_cons, hdot, ↓reduceIte, List.map_cons]
      have hup : Char.toUpper '_' = '_' := by decide
      rw [hup]
      have hno_underscore : ∀ s ∈ RESERVED_WIN_NAMES, s.head? ≠ some '_' := by
        decide
      cases hmem : RESERVED_WIN_NAMES.contains ('_' :: ((truncateClean raw).takeWhile (· != '.')).map Char.toUpper)
      · rfl
      · have hm : ('_' :: ((truncateClean raw).takeWhile (· != '.')).map Char.toUpper) ∈ RESERVED_WIN_NAMES :=
          List.contains_iff_mem.mp hmem
        exact absurd rfl (hno_underscore _ hm)
    · rename_i hnot
      simpa using hnot

/-- Counterexample showing why the old `sparse_file.rs` bug occurred:
    `"CON" + 178 spaces + "x"` was NOT reserved before truncation, so the old check passed,
    and then truncating to 180 chars and trimming trailing spaces exposed `"CON"` (RESERVED)!
    The fixed `sanitizeChars` catches it after truncation and prefixes `'_'`. -/
theorem old_truncate_exposes_reserved_counterexample :
    let raw := "CON".toList ++ List.replicate 178 ' ' ++ ['x']
    let oldAfterTrunc := trimEndDotSpace (raw.take 180)
    isReservedStem raw = false ∧
    oldAfterTrunc = "CON".toList ∧
    isReservedStem oldAfterTrunc = true ∧
    isReservedStem (sanitizeChars raw) = false := by
  decide

/-! ## 2. Path Sandbox Containment & Normalized Subpath Verification -/

inductive PathRoot where
  | relative
  | drive (letter : Char) (abs : Bool)
  | unc
  deriving DecidableEq, Repr

structure AbstractPath where
  root : PathRoot
  segs : List String
  deriving DecidableEq, Repr

def sanitizeDirSeg (seg : String) : Option String :=
  let cleaned := trimEndDotSpace (trimStartSpace (replaceForbidden seg.toList))
  let s := String.ofList cleaned
  if s.isEmpty || s == "." || s == ".." then
    none
  else if isReservedStem cleaned then
    some ("_" ++ s)
  else
    some s

def resolveOutputDir (base : AbstractPath) (req : Option AbstractPath) : AbstractPath :=
  match req with
  | none => base
  | some p =>
    let rawSegs : List String :=
      match p.root with
      | .relative => p.segs
      | _ =>
        if p.root == base.root && base.segs.isPrefixOf p.segs then
          p.segs.drop base.segs.length
        else
          []
    let safeSegs := rawSegs.filterMap sanitizeDirSeg
    { root := base.root, segs := base.segs ++ safeSegs }

private theorem isPrefixOf_append_self {α : Type} [BEq α] [LawfulBEq α] (xs ys : List α) :
    xs.isPrefixOf (xs ++ ys) = true := by
  induction xs with
  | nil => simp [List.isPrefixOf]
  | cons a rest ih => simp [ih]

theorem resolveOutputDir_contained (base : AbstractPath) (req : Option AbstractPath) :
    (resolveOutputDir base req).root = base.root ∧
    base.segs.isPrefixOf (resolveOutputDir base req).segs = true := by
  unfold resolveOutputDir
  cases req with
  | none =>
    refine ⟨rfl, ?_⟩
    have h := isPrefixOf_append_self base.segs []
    rwa [List.append_nil] at h
  | some p =>
    exact ⟨rfl, isPrefixOf_append_self base.segs _⟩

def normalizeSegs : List String → List String → List String
  | acc, [] => acc.reverse
  | acc, "." :: rest => normalizeSegs acc rest
  | acc, "" :: rest => normalizeSegs acc rest
  | _ :: acc, ".." :: rest => normalizeSegs acc rest
  | [], ".." :: rest => normalizeSegs [".."] rest
  | acc, s :: rest => normalizeSegs (s :: acc) rest

def isUnderNormalized (base cand : AbstractPath) : Bool :=
  base.root == cand.root &&
  (normalizeSegs [] base.segs).isPrefixOf (normalizeSegs [] cand.segs)

/-- Counterexample: naive `startsWith` in `open_task_folder` accepts `C:\Users\TOBY\Downloads\..\..\..\Windows\System32`,
    while `isUnderNormalized` REJECTS it! -/
theorem open_task_folder_traversal_blocked :
    let base : AbstractPath := ⟨.drive 'C' true, ["Users", "TOBY", "Downloads"]⟩
    let evil : AbstractPath := ⟨.drive 'C' true, ["Users", "TOBY", "Downloads", "..", "..", "..", "Windows", "System32"]⟩
    base.segs.isPrefixOf evil.segs = true ∧
    isUnderNormalized base evil = false := by
  decide

/-! ## 3. RPC Authentication, Localhost Host Validation & CORS Policy -/

def verifySecret (expectedSecret : List Char) (params : List (List Char)) : Option (List (List Char)) :=
  if expectedSecret.isEmpty then
    none
  else
    match params with
    | first :: rest =>
      if first == "token:".toList ++ expectedSecret then some rest else none
    | [] => none

theorem verifySecret_empty_always_rejects (params : List (List Char)) :
    verifySecret [] params = none := rfl

theorem verifySecret_iff (secret : List Char) (params rest : List (List Char)) :
    verifySecret secret params = some rest ↔
      secret ≠ [] ∧ params = ("token:".toList ++ secret) :: rest := by
  cases secret with
  | nil => simp [verifySecret]
  | cons c cs =>
    cases params with
    | nil => simp [verifySecret]
    | cons hd tl =>
      unfold verifySecret
      simp only [List.isEmpty_cons, Bool.false_eq_true, ↓reduceIte, beq_iff_eq,
        List.cons.injEq, ne_eq, reduceCtorEq, not_false_eq_true, true_and]
      by_cases heq : hd = 't' :: 'o' :: 'k' :: 'e' :: 'n' :: ':' :: c :: cs <;>
        simp [heq, eq_comm]

def isValidLocalHostChars (host portChars : List Char) : Bool :=
  let h := host.map Char.toLower
  h == "127.0.0.1:".toList ++ portChars ||
  h == "localhost:".toList ++ portChars ||
  h == "[::1]:".toList ++ portChars

theorem valid_local_host_blocks_dns_rebinding :
    isValidLocalHostChars "127.0.0.1.attacker.com:6800".toList "6800".toList = false ∧
    isValidLocalHostChars "localhost.evil.test:6800".toList "6800".toList = false ∧
    isValidLocalHostChars "127.0.0.1:6800".toList "6800".toList = true ∧
    isValidLocalHostChars "LOCALHOST:6800".toList "6800".toList = true := by
  decide

def isExtensionOriginChars (origin : List Char) : Bool :=
  let low := origin.map Char.toLower
  "chrome-extension://".toList.isPrefixOf low ||
  "moz-extension://".toList.isPrefixOf low ||
  "extension://".toList.isPrefixOf low

def validateCorsOriginChars (origin : Option (List Char)) (configuredExtId : List Char) : Bool :=
  match origin with
  | none => true
  | some orig =>
    if orig.isEmpty || orig.any (fun c => c.toNat < 0x20 || c == ' ') then
      false
    else if !isExtensionOriginChars orig then
      false
    else
      let extId := configuredExtId.map Char.toLower
      let low := orig.map Char.toLower
      if !extId.isEmpty && "chrome-extension://".toList.isPrefixOf low then
        low == "chrome-extension://".toList ++ extId
      else
        true

/-- Universal CORS Origin Theorem: ANY `http://...` web origin is unconditionally blocked. -/
theorem cors_blocks_all_http_origins (rest configuredExtId : List Char) :
    validateCorsOriginChars (some ("http://".toList ++ rest)) configuredExtId = false := by
  unfold validateCorsOriginChars isExtensionOriginChars
  have hne : ("http://".toList ++ rest).isEmpty = false := rfl
  simp only [hne, Bool.false_or, List.map_append]
  have h1 : "chrome-extension://".toList.isPrefixOf ("http://".toList.map Char.toLower ++ rest.map Char.toLower) = false := by
    simp [List.isPrefixOf]
  have h2 : "moz-extension://".toList.isPrefixOf ("http://".toList.map Char.toLower ++ rest.map Char.toLower) = false := by
    simp [List.isPrefixOf]
  have h3 : "extension://".toList.isPrefixOf ("http://".toList.map Char.toLower ++ rest.map Char.toLower) = false := by
    simp [List.isPrefixOf]
  rw [h1, h2, h3]
  split <;> rfl

/-- Universal CORS Origin Theorem: ANY `https://...` web origin is unconditionally blocked. -/
theorem cors_blocks_all_https_origins (rest configuredExtId : List Char) :
    validateCorsOriginChars (some ("https://".toList ++ rest)) configuredExtId = false := by
  unfold validateCorsOriginChars isExtensionOriginChars
  have hne : ("https://".toList ++ rest).isEmpty = false := rfl
  simp only [hne, Bool.false_or, List.map_append]
  have h1 : "chrome-extension://".toList.isPrefixOf ("https://".toList.map Char.toLower ++ rest.map Char.toLower) = false := by
    simp [List.isPrefixOf]
  have h2 : "moz-extension://".toList.isPrefixOf ("https://".toList.map Char.toLower ++ rest.map Char.toLower) = false := by
    simp [List.isPrefixOf]
  have h3 : "extension://".toList.isPrefixOf ("https://".toList.map Char.toLower ++ rest.map Char.toLower) = false := by
    simp [List.isPrefixOf]
  rw [h1, h2, h3]
  split <;> rfl

/-! ## 4. Domain Suffix Boundary & Extension Cookie Isolation -/

def endsWithChars (xs suffix : List Char) : Bool :=
  suffix.reverse.isPrefixOf xs.reverse

/-- Safe DNS label-boundary suffix matcher: matches `domain` or `*.domain`, NEVER `evil<domain>`. -/
def hostMatchesDomainChars (host domain : List Char) : Bool :=
  let h := host.map Char.toLower
  let d := domain.map Char.toLower
  h == d || endsWithChars h ('.' :: d)

/-- Counterexample proving `cloud_drives.rs` naive `endsWith` matched lookalike domains. -/
theorem domain_suffix_blocks_lookalike :
    endsWithChars "evilbaidu.com".toList "baidu.com".toList = true ∧
    hostMatchesDomainChars "evilbaidu.com".toList "baidu.com".toList = false ∧
    hostMatchesDomainChars "pan.baidu.com".toList "baidu.com".toList = true ∧
    hostMatchesDomainChars "baidu.com".toList "baidu.com".toList = true := by
  decide

/-- Extension Cookie Isolation: a cookie belonging to `cookieDomain` may ONLY be sent to
    `targetHost` when `hostMatchesDomainChars targetHost cookieDomain = true`. -/
def cookieAllowedForTarget (targetHost cookieDomain : List Char) : Bool :=
  hostMatchesDomainChars targetHost cookieDomain

theorem cross_origin_referrer_cookie_blocked :
    cookieAllowedForTarget "untrusted-mirror.example.com".toList "github.com".toList = false ∧
    cookieAllowedForTarget "objects.githubusercontent.com".toList "github.com".toList = false ∧
    cookieAllowedForTarget "api.github.com".toList "github.com".toList = true := by
  decide

end TdmFormal.Security
