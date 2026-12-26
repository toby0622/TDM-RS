/-!
# TDM-RS HLS / DASH Segmented Pipeline Deadlock & Reassembly Formal Verification

Corresponds to `crates/tdm-engine/src/hls_runner.rs`.

Verified properties:
1. **Deadlock Counterexample (Original Buggy Design)**:
   In the original `hls_runner.rs`, workers executed `idx := cursor.fetch_add(1)` BEFORE
   `mem_sem.acquire_owned()`. We prove that a circular-wait deadlock is REACHABLE from the
   initial state, and once deadlocked the writer and semaphore can never recover.
2. **Deadlock-Freedom Theorem (Fixed Design)**:
   When workers acquire `mem_sem` FIRST and increment `cursor` ONLY while holding a permit,
   every non-terminal reachable state has at least one enabled progress transition —
   circular-wait deadlock is mathematically IMPOSSIBLE.
3. **Exact Ordered Output Theorem**:
   The sequential disk writer always writes `[0, 1, ..., nextWrite - 1]` in exact order,
   and upon termination (`nextWrite = totalSegs`) the entire stream is assembled losslessly.
-/

namespace TdmFormal.HlsPipeline

/-! ## 1. Buggy Model (`fetch_add` before `mem_sem.acquire`) -> Reachable Deadlock -/

inductive BuggyWorkerState where
  | idle
  | waitingPermit (idx : Nat)
  | fetching (idx : Nat)
  deriving DecidableEq, Repr

structure BuggyHlsState where
  totalSegs : Nat
  maxPermits : Nat
  permits : Nat
  cursor : Nat
  nextWrite : Nat
  pending : List Nat
  workers : List BuggyWorkerState
  deriving Repr

def BuggyDeadlocked (s : BuggyHlsState) : Prop :=
  s.nextWrite < s.totalSegs ∧
  s.permits = 0 ∧
  s.nextWrite ∉ s.pending ∧
  (∀ w ∈ s.workers, ∀ idx, w ≠ BuggyWorkerState.fetching idx)

/-- Transitions of the buggy HLS runner (`fetch_add` BEFORE `mem_sem.acquire`). -/
inductive BuggyStep : BuggyHlsState → BuggyHlsState → Prop where
  | fetchCursor {s : BuggyHlsState} (i : Nat) (hi : i < s.workers.length)
      (hidle : s.workers[i] = .idle) (hlt : s.cursor < s.totalSegs) :
      BuggyStep s {
        s with
        cursor := s.cursor + 1
        workers := s.workers.set i (.waitingPermit s.cursor)
      }
  | acquirePermit {s : BuggyHlsState} (i : Nat) (hi : i < s.workers.length) (idx : Nat)
      (hwait : s.workers[i] = .waitingPermit idx) (hp : 0 < s.permits) :
      BuggyStep s {
        s with
        permits := s.permits - 1
        workers := s.workers.set i (.fetching idx)
      }
  | deliver {s : BuggyHlsState} (i : Nat) (hi : i < s.workers.length) (idx : Nat)
      (hfetch : s.workers[i] = .fetching idx) :
      BuggyStep s {
        s with
        pending := idx :: s.pending
        workers := s.workers.set i .idle
      }
  | writerFlush {s : BuggyHlsState} (hmem : s.nextWrite ∈ s.pending) :
      BuggyStep s {
        s with
        permits := s.permits + 1
        nextWrite := s.nextWrite + 1
        pending := s.pending.erase s.nextWrite
      }

inductive BuggyReach : BuggyHlsState → BuggyHlsState → Prop where
  | refl (s : BuggyHlsState) : BuggyReach s s
  | step {a b c : BuggyHlsState} : BuggyStep a b → BuggyReach b c → BuggyReach a c

/-- Concrete Formal Counterexample: With 2 workers, 2 memory permits, and 4 segments,
    starting from the clean initial state, the original `fetch_add`-before-`acquire`
    ordering reaches a PERMANENT DEADLOCK in 7 steps. -/
theorem buggy_hls_deadlock_reachable :
    let init : BuggyHlsState := {
      totalSegs := 4
      maxPermits := 2
      permits := 2
      cursor := 0
      nextWrite := 0
      pending := []
      workers := [.idle, .idle]
    }
    ∃ dead : BuggyHlsState, BuggyReach init dead ∧ BuggyDeadlocked dead := by
  intro init
  let s1 : BuggyHlsState := { init with cursor := 1, workers := [.waitingPermit 0, .idle] }
  let s2 : BuggyHlsState := { s1 with cursor := 2, workers := [.waitingPermit 0, .waitingPermit 1] }
  let s3 : BuggyHlsState := { s2 with permits := 1, workers := [.waitingPermit 0, .fetching 1] }
  let s4 : BuggyHlsState := { s3 with pending := [1], workers := [.waitingPermit 0, .idle] }
  let s5 : BuggyHlsState := { s4 with cursor := 3, workers := [.waitingPermit 0, .waitingPermit 2] }
  let s6 : BuggyHlsState := { s5 with permits := 0, workers := [.waitingPermit 0, .fetching 2] }
  let s7 : BuggyHlsState := { s6 with pending := [2, 1], workers := [.waitingPermit 0, .idle] }
  refine ⟨s7, ?_, ?_⟩
  · apply BuggyReach.step (BuggyStep.fetchCursor (s := init) 0 (by decide) rfl (by decide))
    apply BuggyReach.step (BuggyStep.fetchCursor (s := s1) 1 (by decide) rfl (by decide))
    apply BuggyReach.step (BuggyStep.acquirePermit (s := s2) 1 (by decide) 1 rfl (by decide))
    apply BuggyReach.step (BuggyStep.deliver (s := s3) 1 (by decide) 1 rfl)
    apply BuggyReach.step (BuggyStep.fetchCursor (s := s4) 1 (by decide) rfl (by decide))
    apply BuggyReach.step (BuggyStep.acquirePermit (s := s5) 1 (by decide) 2 rfl (by decide))
    apply BuggyReach.step (BuggyStep.deliver (s := s6) 1 (by decide) 2 rfl)
    exact BuggyReach.refl s7
  · refine ⟨by decide, rfl, by decide, ?_⟩
    intro w hw idx
    simp only [s7, List.mem_cons, List.not_mem_nil, or_false] at hw
    rcases hw with rfl | rfl <;> intro h <;> cases h

/-- Once in a `BuggyDeadlocked` state, NO transition can ever free a permit or advance `nextWrite`. -/
theorem buggy_deadlocked_blocks_writer_and_permits {s s' : BuggyHlsState}
    (hd : BuggyDeadlocked s) (hstep : BuggyStep s s') :
    s'.permits = 0 ∧ s'.nextWrite = s.nextWrite ∧ s'.pending = s.pending := by
  rcases hd with ⟨_, hp0, hnotmem, hnofetch⟩
  cases hstep with
  | fetchCursor _ _ _ _ => exact ⟨hp0, rfl, rfl⟩
  | acquirePermit _ _ _ _ hp => omega
  | deliver i hi idx hfetch =>
    exact absurd hfetch (hnofetch _ (List.getElem_mem hi) idx)
  | writerFlush hmem =>
    exact absurd hmem hnotmem

/-! ## 2. Fixed Model (`mem_sem.acquire` BEFORE `fetch_add`) -> Deadlock-Free & Ordered -/

inductive FixedWorkerState where
  | idle
  | hasPermit
  | fetching (idx : Nat)
  deriving DecidableEq, Repr

structure FixedHlsState where
  totalSegs : Nat
  maxPermits : Nat
  permits : Nat
  cursor : Nat
  nextWrite : Nat
  pending : List Nat
  written : List Nat
  workers : List FixedWorkerState
  deriving Repr

def workerPermitCount : List FixedWorkerState → Nat
  | [] => 0
  | .idle :: rest => workerPermitCount rest
  | .hasPermit :: rest => 1 + workerPermitCount rest
  | .fetching _ :: rest => 1 + workerPermitCount rest

def fetchingIndices : List FixedWorkerState → List Nat
  | [] => []
  | .fetching idx :: rest => idx :: fetchingIndices rest
  | _ :: rest => fetchingIndices rest

def countOcc (xs : List Nat) (x : Nat) : Nat :=
  match xs with
  | [] => 0
  | y :: rest => (if y = x then 1 else 0) + countOcc rest x

theorem countOcc_eq_zero_iff {xs : List Nat} {x : Nat} :
    countOcc xs x = 0 ↔ x ∉ xs := by
  induction xs with
  | nil => simp [countOcc]
  | cons y rest ih =>
    simp only [countOcc, List.mem_cons, not_or]
    by_cases h : y = x
    · subst h; simp
    · simp [h, ih, Ne.symm h]

theorem countOcc_pos_iff {xs : List Nat} {x : Nat} :
    0 < countOcc xs x ↔ x ∈ xs := by
  have h := countOcc_eq_zero_iff (xs := xs) (x := x)
  constructor
  · intro hpos
    by_cases hmem : x ∈ xs
    · exact hmem
    · have := h.mpr hmem; omega
  · intro hmem
    cases hc : countOcc xs x with
    | zero => exact absurd hmem (h.mp hc)
    | succ _ => exact Nat.zero_lt_succ _

theorem countOcc_erase (xs : List Nat) (x y : Nat) :
    countOcc (xs.erase x) y =
      if y = x then countOcc xs y - 1 else countOcc xs y := by
  induction xs with
  | nil => simp [countOcc]
  | cons z rest ih =>
    by_cases hzx : z = x
    · subst hzx
      simp only [List.erase_cons_head, countOcc]
      by_cases hyz : y = z
      · subst hyz; simp
      · have hzy : z ≠ y := Ne.symm hyz
        simp [hyz, hzy]
    · have hbeq : (z == x) = false := beq_false_of_ne hzx
      rw [List.erase_cons, hbeq]
      simp only [Bool.false_eq_true, ↓reduceIte, countOcc, ih]
      by_cases hyx : y = x
      · subst hyx
        simp only [hzx, ↓reduceIte, Nat.zero_add]
      · simp only [hyx, ↓reduceIte]

theorem list_length_erase_of_mem {α : Type} [BEq α] [LawfulBEq α] {xs : List α} {x : α}
    (h : x ∈ xs) : (xs.erase x).length + 1 = xs.length := by
  induction xs with
  | nil => simp at h
  | cons y rest ih =>
    by_cases hyx : y = x
    · subst hyx; simp
    · have hbeq : (y == x) = false := beq_false_of_ne hyx
      rw [List.erase_cons, hbeq]
      simp only [Bool.false_eq_true, ↓reduceIte, List.length_cons]
      have hm : x ∈ rest := by
        simp only [List.mem_cons] at h
        rcases h with rfl | hr
        · exact absurd rfl hyx
        · exact hr
      have := ih hm
      omega

theorem workerPermitCount_set
    (ws : List FixedWorkerState) (i : Nat) (w' : FixedWorkerState) (hi : i < ws.length) :
    workerPermitCount (ws.set i w') + (if ws[i] = .idle then 0 else 1) =
      workerPermitCount ws + (if w' = .idle then 0 else 1) := by
  induction ws generalizing i with
  | nil => simp at hi
  | cons w rest ih =>
    cases i with
    | zero =>
      cases w <;> cases w' <;> simp [List.set, workerPermitCount] <;> omega
    | succ k =>
      have hk : k < rest.length := by simpa using hi
      have hsub := ih k hk
      cases w <;> simp only [List.set, List.getElem_cons_succ, workerPermitCount] at hsub ⊢ <;> omega

theorem fetchingIndices_set_countOcc
    (ws : List FixedWorkerState) (i : Nat) (w' : FixedWorkerState) (x : Nat) (hi : i < ws.length) :
    countOcc (fetchingIndices (ws.set i w')) x +
        (match ws[i] with | .fetching k => if k = x then 1 else 0 | _ => 0) =
      countOcc (fetchingIndices ws) x +
        (match w' with | .fetching k => if k = x then 1 else 0 | _ => 0) := by
  induction ws generalizing i with
  | nil => simp at hi
  | cons w rest ih =>
    cases i with
    | zero =>
      cases w <;> cases w' <;> simp [List.set, fetchingIndices, countOcc] <;> omega
    | succ k =>
      have hk : k < rest.length := by simpa using hi
      have hsub := ih k hk
      cases w <;> simp only [List.set, List.getElem_cons_succ, fetchingIndices, countOcc] at hsub ⊢ <;> omega

/-- Core inductive invariant of the fixed HLS pipeline. -/
def FixedInv (s : FixedHlsState) : Prop :=
  1 ≤ s.maxPermits ∧
  1 ≤ s.workers.length ∧
  s.nextWrite ≤ s.cursor ∧
  s.cursor ≤ s.totalSegs ∧
  s.permits + workerPermitCount s.workers + s.pending.length = s.maxPermits ∧
  (∀ x, countOcc (fetchingIndices s.workers) x + countOcc s.pending x =
    if s.nextWrite ≤ x ∧ x < s.cursor then 1 else 0) ∧
  s.written = List.range s.nextWrite

inductive FixedStep : FixedHlsState → FixedHlsState → Prop where
  | acquirePermit {s : FixedHlsState} (i : Nat) (hi : i < s.workers.length)
      (hidle : s.workers[i] = .idle) (hp : 0 < s.permits) :
      FixedStep s {
        s with
        permits := s.permits - 1
        workers := s.workers.set i .hasPermit
      }
  | fetchCursor {s : FixedHlsState} (i : Nat) (hi : i < s.workers.length)
      (hhas : s.workers[i] = .hasPermit) (hlt : s.cursor < s.totalSegs) :
      FixedStep s {
        s with
        cursor := s.cursor + 1
        workers := s.workers.set i (.fetching s.cursor)
      }
  | releaseUnusedPermit {s : FixedHlsState} (i : Nat) (hi : i < s.workers.length)
      (hhas : s.workers[i] = .hasPermit) (hdone : s.cursor = s.totalSegs) :
      FixedStep s {
        s with
        permits := s.permits + 1
        workers := s.workers.set i .idle
      }
  | deliver {s : FixedHlsState} (i : Nat) (hi : i < s.workers.length) (idx : Nat)
      (hfetch : s.workers[i] = .fetching idx) :
      FixedStep s {
        s with
        pending := idx :: s.pending
        workers := s.workers.set i .idle
      }
  | writerFlush {s : FixedHlsState} (hmem : s.nextWrite ∈ s.pending) :
      FixedStep s {
        s with
        permits := s.permits + 1
        nextWrite := s.nextWrite + 1
        pending := s.pending.erase s.nextWrite
        written := s.written ++ [s.nextWrite]
      }

private theorem workerPermitCount_replicate_idle (n : Nat) :
    workerPermitCount (List.replicate n .idle) = 0 := by
  induction n with
  | zero => rfl
  | succ k ih => simpa [List.replicate, workerPermitCount] using ih

private theorem fetchingIndices_replicate_idle (n : Nat) :
    fetchingIndices (List.replicate n .idle) = [] := by
  induction n with
  | zero => rfl
  | succ k ih => simpa [List.replicate, fetchingIndices] using ih

theorem fixed_hls_init_inv (totalSegs maxPermits numWorkers : Nat)
    (hp : 1 ≤ maxPermits) (hw : 1 ≤ numWorkers) :
    FixedInv {
      totalSegs := totalSegs
      maxPermits := maxPermits
      permits := maxPermits
      cursor := 0
      nextWrite := 0
      pending := []
      written := []
      workers := List.replicate numWorkers .idle
    } := by
  refine ⟨hp, by simp [hw], Nat.le_refl 0, Nat.zero_le _, ?_, ?_, rfl⟩
  · simp [workerPermitCount_replicate_idle]
  · intro x; simp [fetchingIndices_replicate_idle, countOcc]

/-- Every transition of the fixed HLS runner preserves `FixedInv`. -/
theorem fixed_hls_step_preserves_inv {s s' : FixedHlsState}
    (hinv : FixedInv s) (hstep : FixedStep s s') : FixedInv s' := by
  rcases hinv with ⟨hmp, hwl, hnc, hct, hperm, hcov, hwrit⟩
  cases hstep with
  | acquirePermit i hi hidle hp =>
    refine ⟨hmp, by simpa using hwl, hnc, hct, ?_, ?_, hwrit⟩
    · dsimp only
      have hpc := workerPermitCount_set s.workers i .hasPermit hi
      simp only [hidle, ↓reduceIte, reduceCtorEq] at hpc
      omega
    · intro x
      dsimp only
      have hfc := fetchingIndices_set_countOcc s.workers i .hasPermit x hi
      simp only [hidle] at hfc
      have := hcov x
      omega
  | fetchCursor i hi hhas hlt =>
    refine ⟨hmp, by simpa using hwl, by dsimp only; omega, by dsimp only; omega, ?_, ?_, hwrit⟩
    · dsimp only
      have hpc := workerPermitCount_set s.workers i (.fetching s.cursor) hi
      simp only [hhas, reduceCtorEq, ↓reduceIte] at hpc
      omega
    · intro x
      dsimp only
      have hfc := fetchingIndices_set_countOcc s.workers i (.fetching s.cursor) x hi
      simp only [hhas] at hfc
      have h0 := hcov x
      by_cases hxc : s.cursor = x
      · subst hxc
        simp only [↓reduceIte] at hfc
        split at h0 <;> split <;> omega
      · simp only [hxc, ↓reduceIte] at hfc
        split at h0 <;> split <;> omega
  | releaseUnusedPermit i hi hhas hdone =>
    refine ⟨hmp, by simpa using hwl, hnc, hct, ?_, ?_, hwrit⟩
    · dsimp only
      have hpc := workerPermitCount_set s.workers i .idle hi
      simp only [hhas, reduceCtorEq, ↓reduceIte] at hpc
      omega
    · intro x
      dsimp only
      have hfc := fetchingIndices_set_countOcc s.workers i .idle x hi
      simp only [hhas] at hfc
      have := hcov x
      omega
  | deliver i hi idx hfetch =>
    refine ⟨hmp, by simpa using hwl, hnc, hct, ?_, ?_, hwrit⟩
    · dsimp only
      have hpc := workerPermitCount_set s.workers i .idle hi
      simp only [hfetch, reduceCtorEq, ↓reduceIte] at hpc
      simp only [List.length_cons]
      omega
    · intro x
      dsimp only
      have hfc := fetchingIndices_set_countOcc s.workers i .idle x hi
      simp only [hfetch] at hfc
      have h0 := hcov x
      simp only [countOcc]
      by_cases heq : idx = x
      · simp only [heq, ↓reduceIte] at hfc ⊢; omega
      · simp only [heq, ↓reduceIte] at hfc ⊢; omega
  | writerFlush hmem =>
    have hlt_cur : s.nextWrite < s.cursor := by
      have h0 := hcov s.nextWrite
      have hpos : 0 < countOcc s.pending s.nextWrite := countOcc_pos_iff.mpr hmem
      split at h0 <;> omega
    refine ⟨hmp, hwl, by dsimp only; omega, hct, ?_, ?_, ?_⟩
    · have hlen := list_length_erase_of_mem hmem
      dsimp only; omega
    · intro x
      have h0 := hcov x
      dsimp only
      rw [countOcc_erase]
      by_cases hxn : x = s.nextWrite
      · subst hxn
        have hpos : 0 < countOcc s.pending s.nextWrite := countOcc_pos_iff.mpr hmem
        simp only [↓reduceIte]
        split at h0 <;> split <;> omega
      · simp only [hxn, ↓reduceIte]
        split at h0 <;> split <;> omega
    · dsimp only
      rw [hwrit, List.range_succ]

private theorem exists_non_idle_of_permit_count_pos
    {ws : List FixedWorkerState} (h : 0 < workerPermitCount ws) :
    ∃ i, ∃ (_ : i < ws.length), ws[i] ≠ .idle := by
  induction ws with
  | nil => simp [workerPermitCount] at h
  | cons w rest ih =>
    cases w with
    | idle =>
      simp only [workerPermitCount] at h
      rcases ih h with ⟨k, hk, hne⟩
      exact ⟨k + 1, Nat.succ_lt_succ hk, hne⟩
    | hasPermit => exact ⟨0, Nat.zero_lt_succ _, fun h => by cases h⟩
    | fetching _ => exact ⟨0, Nat.zero_lt_succ _, fun h => by cases h⟩

private theorem pending_empty_of_all_zero {xs : List Nat}
    (hz : ∀ x, countOcc xs x = 0) : xs = [] := by
  cases xs with
  | nil => rfl
  | cons y rest =>
    have h := hz y
    simp [countOcc] at h

/-- **Deadlock-Freedom Theorem**: In ANY reachable non-terminal state (`nextWrite < totalSegs`)
    satisfying `FixedInv`, at least one progress transition is ALWAYS enabled! -/
theorem fixed_hls_deadlock_free {s : FixedHlsState}
    (hinv : FixedInv s) (_hnotdone : s.nextWrite < s.totalSegs) :
    ∃ s', FixedStep s s' := by
  rcases hinv with ⟨hmp, hwl, hnc, hct, hperm, hcov, _⟩
  by_cases hpc : 0 < workerPermitCount s.workers
  · rcases exists_non_idle_of_permit_count_pos hpc with ⟨i, hi, hne⟩
    cases hw : s.workers[i] with
    | idle => exact absurd hw hne
    | hasPermit =>
      by_cases hcur : s.cursor < s.totalSegs
      · exact ⟨_, FixedStep.fetchCursor i hi hw hcur⟩
      · exact ⟨_, FixedStep.releaseUnusedPermit i hi hw (by omega)⟩
    | fetching idx =>
      exact ⟨_, FixedStep.deliver i hi idx hw⟩
  · have hpc0 : workerPermitCount s.workers = 0 := by omega
    by_cases hmem : s.nextWrite ∈ s.pending
    · exact ⟨_, FixedStep.writerFlush hmem⟩
    · have hfi_zero : ∀ x, countOcc (fetchingIndices s.workers) x = 0 := by
        have hgo : ∀ ws : List FixedWorkerState, workerPermitCount ws = 0 →
            fetchingIndices ws = [] := by
          intro ws h0
          induction ws with
          | nil => rfl
          | cons w rest ih =>
            cases w with
            | idle => exact ih h0
            | hasPermit => simp [workerPermitCount] at h0
            | fetching _ => simp [workerPermitCount] at h0
        intro x; rw [hgo s.workers hpc0]; rfl
      have hcur_eq : s.cursor = s.nextWrite := by
        have h0 := hcov s.nextWrite
        rw [hfi_zero s.nextWrite, countOcc_eq_zero_iff.mpr hmem] at h0
        split at h0 <;> omega
      have hpend_empty : s.pending = [] := by
        apply pending_empty_of_all_zero
        intro x
        have h0 := hcov x
        rw [hfi_zero x, hcur_eq] at h0
        split at h0 <;> omega
      have hp_pos : 0 < s.permits := by
        rw [hpc0, hpend_empty] at hperm; simp at hperm; omega
      have hw0_lt : 0 < s.workers.length := by omega
      have hw0_idle : s.workers[0]'hw0_lt = .idle := by
        cases h0w : s.workers[0]'hw0_lt with
        | idle => rfl
        | hasPermit =>
          have hset := workerPermitCount_set s.workers 0 .idle hw0_lt
          simp [h0w, hpc0] at hset
        | fetching _ =>
          have hset := workerPermitCount_set s.workers 0 .idle hw0_lt
          simp [h0w, hpc0] at hset
      exact ⟨_, FixedStep.acquirePermit 0 hw0_lt hw0_idle hp_pos⟩

/-- **Exact Ordered Reassembly Theorem**: When the pipeline completes (`nextWrite = totalSegs`),
    the writer has flushed segments `[0, 1, ..., totalSegs - 1]` in exact sequential order
    and `pending` is empty. -/
theorem fixed_hls_exact_order {s : FixedHlsState}
    (hinv : FixedInv s) (hdone : s.nextWrite = s.totalSegs) :
    s.written = List.range s.totalSegs ∧ s.pending = [] := by
  rcases hinv with ⟨_, _, hnc, hct, _, hcov, hwrit⟩
  constructor
  · rw [hwrit, hdone]
  · apply pending_empty_of_all_zero
    intro x
    have h0 := hcov x
    split at h0 <;> omega

/-! ## 3. Resumable Atomic-Staging HLS Pipeline (`download_segmented_to_part`) -/

/-- A segment is verified complete across crash/pause restarts ONLY when BOTH its `redb`
    bitmap bit AND its atomically renamed on-disk `.bin` staging file are present. -/
def verifiedDone (persisted onDisk : Nat → Bool) (idx : Nat) : Bool :=
  persisted idx && onDisk idx

/-- Worklist of missing/unverified segments built on startup or resume. -/
def buildResumeTodo (totalSegs : Nat) (persisted onDisk : Nat → Bool) : List Nat :=
  (List.range totalSegs).filter (fun idx => !(verifiedDone persisted onDisk idx))

theorem mem_buildResumeTodo {totalSegs idx : Nat} {persisted onDisk : Nat → Bool} :
    idx ∈ buildResumeTodo totalSegs persisted onDisk ↔
      idx < totalSegs ∧ verifiedDone persisted onDisk idx = false := by
  simp [buildResumeTodo, List.mem_filter, List.mem_range]

/-- **Exact Resume Partition Theorem**: Every segment `idx < totalSegs` is either already
    verified complete (skipped without redundant re-download) OR placed in `buildResumeTodo`,
    and never both. -/
theorem resume_partition_exact (totalSegs idx : Nat) (hlt : idx < totalSegs)
    (persisted onDisk : Nat → Bool) :
    (verifiedDone persisted onDisk idx = true ∧
      idx ∉ buildResumeTodo totalSegs persisted onDisk) ∨
    (verifiedDone persisted onDisk idx = false ∧
      idx ∈ buildResumeTodo totalSegs persisted onDisk) := by
  cases h : verifiedDone persisted onDisk idx with
  | true =>
    left
    refine ⟨rfl, ?_⟩
    rw [mem_buildResumeTodo]
    intro ⟨_, hf⟩
    simp [h] at hf
  | false =>
    right
    exact ⟨rfl, mem_buildResumeTodo.mpr ⟨hlt, h⟩⟩

/-- **Fail-Closed Disk Verification Theorem**: Even if `redb` recorded bit `idx` as done,
    if the staged `.bin` file is missing from disk (e.g. OS crash before sync or deletion),
    `idx` is ALWAYS scheduled for re-download. -/
theorem resume_missing_disk_file_redownloaded (totalSegs idx : Nat) (hlt : idx < totalSegs)
    (persisted onDisk : Nat → Bool) (hmissing : onDisk idx = false) :
    idx ∈ buildResumeTodo totalSegs persisted onDisk := by
  rw [mem_buildResumeTodo]
  refine ⟨hlt, ?_⟩
  simp [verifiedDone, hmissing]

/-- **Resumable Ordered Assembly Completeness Theorem**:
    If previously verified on-disk segments remain intact and workers atomically write every
    segment in `buildResumeTodo`, then ALL segments `[0, ..., totalSegs - 1]` are present on
    disk for lossless sequential concatenation. -/
theorem resumable_assembly_complete (totalSegs : Nat)
    (persisted onDisk onDisk' : Nat → Bool)
    (hpreserve : ∀ j, onDisk j = true → onDisk' j = true)
    (hworkers : ∀ j, j ∈ buildResumeTodo totalSegs persisted onDisk → onDisk' j = true) :
    ∀ idx, idx < totalSegs → onDisk' idx = true := by
  intro idx hlt
  cases h : verifiedDone persisted onDisk idx with
  | true =>
    have hdisk : onDisk idx = true := by
      unfold verifiedDone at h
      cases hd : onDisk idx <;> simp [hd] at h
      rfl
    exact hpreserve idx hdisk
  | false =>
    exact hworkers idx (mem_buildResumeTodo.mpr ⟨hlt, h⟩)

end TdmFormal.HlsPipeline
