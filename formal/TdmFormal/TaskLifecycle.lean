/-!
# TDM-RS Task Lifecycle, Crash Recovery, Anti-Resurrection & Resume Validator Formalization

Corresponds to `crates/tdm-core/src/state.rs`, `crates/tdm-engine/src/manager.rs`,
`crates/tdm-engine/src/direct_runner.rs`, and `src-tauri/src/main.rs`.

Verified properties:
1. Crash recovery (`normalizeStale`) converts all in-flight states to `Paused`,
   preserves terminal states, and is idempotent.
2. Anti-Resurrection Tombstone Theorem: proves the resurrection race in the original
   `remove_task` / `TauriProgressSink` / React rAF batching, and proves that tombstoning
   guarantees a deleted task can NEVER resurrect under arbitrary delayed progress events.
3. Resume Validator Soundness (ETag / Last-Modified): proves that failing closed on missing
   or mismatched validators prevents mixing stale blocks from a modified remote file.
-/

namespace TdmFormal.TaskLifecycle

inductive TaskStatus where
  | queued
  | probing
  | downloading
  | muxing
  | paused
  | completed
  | failed
  | cancelled
  deriving DecidableEq, Repr

def TaskStatus.isTerminal : TaskStatus → Bool
  | .completed | .failed | .cancelled => true
  | _ => false

def TaskStatus.isInFlight : TaskStatus → Bool
  | .queued | .probing | .downloading | .muxing => true
  | _ => false

def normalizeStale (s : TaskStatus) : TaskStatus :=
  if s.isInFlight then .paused else s

theorem normalizeStale_idempotent (s : TaskStatus) :
    normalizeStale (normalizeStale s) = normalizeStale s := by
  cases s <;> rfl

theorem normalizeStale_clears_inflight (s : TaskStatus) :
    (normalizeStale s).isInFlight = false := by
  cases s <;> rfl

theorem normalizeStale_preserves_terminal (s : TaskStatus) (ht : s.isTerminal = true) :
    normalizeStale s = s := by
  cases s <;> simp [TaskStatus.isTerminal] at ht <;> rfl

/-! ## 2. Anti-Resurrection Tombstone Model -/

abbrev TaskId := Nat

def buggyRemove (tasks : TaskId → Option TaskStatus) (id : TaskId) : TaskId → Option TaskStatus :=
  fun k => if k = id then none else tasks k

def buggyOnProgress (tasks : TaskId → Option TaskStatus) (id : TaskId) (st : TaskStatus) :
    TaskId → Option TaskStatus :=
  fun k => if k = id then some st else tasks k

theorem buggy_remove_resurrection_counterexample :
    let t0 : TaskId → Option TaskStatus := fun k => if k = 1 then some .downloading else none
    let t1 := buggyRemove t0 1
    let t2 := buggyOnProgress t1 1 .downloading
    t1 1 = none ∧ t2 1 = some .downloading := by
  decide

/-- Fixed Sink/UI state with removal tombstones. -/
structure SinkState where
  tasks : TaskId → Option TaskStatus
  tombstones : TaskId → Bool

def sinkRemove (st : SinkState) (id : TaskId) : SinkState :=
  {
    tasks := fun k => if k = id then none else st.tasks k
    tombstones := fun k => if k = id then true else st.tombstones k
  }

def sinkOnProgress (st : SinkState) (id : TaskId) (status : TaskStatus) : SinkState :=
  if st.tombstones id then
    st
  else
    match st.tasks id with
    | some .completed => st
    | _ =>
      { st with tasks := fun k => if k = id then some status else st.tasks k }

/-- Invariant: Every tombstoned task is absent from `tasks`. -/
def TombstoneInv (st : SinkState) : Prop :=
  ∀ id, st.tombstones id = true → st.tasks id = none

theorem sinkRemove_preserves_inv (st : SinkState) (h : TombstoneInv st) (id : TaskId) :
    TombstoneInv (sinkRemove st id) := by
  intro k hk
  unfold sinkRemove at hk ⊢
  by_cases hki : k = id
  · subst hki; simp
  · simp only [hki, ↓reduceIte] at hk ⊢
    exact h k hk

theorem sinkOnProgress_tombstones (st : SinkState) (id : TaskId) (status : TaskStatus) :
    (sinkOnProgress st id status).tombstones = st.tombstones := by
  unfold sinkOnProgress
  cases st.tombstones id
  · cases st.tasks id with
    | none => rfl
    | some s => cases s <;> rfl
  · rfl

theorem sinkOnProgress_preserves_inv (st : SinkState) (h : TombstoneInv st)
    (id : TaskId) (status : TaskStatus) :
    TombstoneInv (sinkOnProgress st id status) := by
  intro k hk
  rw [sinkOnProgress_tombstones] at hk
  unfold sinkOnProgress
  cases ht : st.tombstones id with
  | true => exact h k hk
  | false =>
    simp only [Bool.false_eq_true, ↓reduceIte]
    cases st.tasks id with
    | none =>
      dsimp only
      by_cases hki : k = id
      · subst hki; simp [ht] at hk
      · simp only [hki, ↓reduceIte]; exact h k hk
    | some s =>
      cases s with
      | completed => exact h k hk
      | queued | probing | downloading | muxing | paused | failed | cancelled =>
        dsimp only
        by_cases hki : k = id
        · subst hki; simp [ht] at hk
        · simp only [hki, ↓reduceIte]; exact h k hk

def applyProgressTrace (st : SinkState) : List (TaskId × TaskStatus) → SinkState
  | [] => st
  | (id, status) :: rest => applyProgressTrace (sinkOnProgress st id status) rest

theorem tombstone_prevents_resurrection
    (st : SinkState) (hinv : TombstoneInv st) (removedId : TaskId)
    (events : List (TaskId × TaskStatus)) :
    (applyProgressTrace (sinkRemove st removedId) events).tasks removedId = none := by
  suffices h : ∀ s : SinkState, TombstoneInv s → s.tombstones removedId = true →
      (applyProgressTrace s events).tasks removedId = none by
    apply h (sinkRemove st removedId) (sinkRemove_preserves_inv st hinv removedId)
    simp [sinkRemove]
  induction events with
  | nil =>
    intro s hs ht
    exact hs removedId ht
  | cons ev rest ih =>
    intro s hs ht
    rcases ev with ⟨id, status⟩
    apply ih (sinkOnProgress s id status) (sinkOnProgress_preserves_inv s hs id status)
    rw [sinkOnProgress_tombstones]
    exact ht

/-- `Completed` is absorbing under `sinkOnProgress` (late `Downloading`/`Queued` events cannot regress it). -/
theorem completed_is_absorbing (st : SinkState) (id : TaskId) (newStatus : TaskStatus)
    (hdone : st.tasks id = some .completed) :
    (sinkOnProgress st id newStatus).tasks id = some .completed := by
  unfold sinkOnProgress
  split
  · exact hdone
  · simp [hdone]

/-! ## 3. Resume Validator Soundness (ETag / Last-Modified) -/

def buggyValidatorMatches (saved cur : Option String) : Bool :=
  match saved, cur with
  | some s, some c => s == c
  | _, _ => true

theorem buggy_validator_accepts_missing_probe :
    buggyValidatorMatches (some "etag:\"v1\"") none = true := rfl

def strictValidatorMatches (saved cur : Option String) : Bool :=
  match saved, cur with
  | some s, some c => s == c
  | none, none => true
  | _, _ => false

theorem strict_validator_rejects_mismatch (v1 v2 : String) (hne : v1 ≠ v2) :
    strictValidatorMatches (some v1) (some v2) = false := by
  unfold strictValidatorMatches
  exact beq_false_of_ne hne

theorem strict_validator_rejects_dropped_validator (v1 : String) :
    strictValidatorMatches (some v1) none = false := rfl

theorem strict_validator_rejects_unvalidated_resume (v2 : String) :
    strictValidatorMatches none (some v2) = false := rfl

theorem strict_validator_accepts_identical (v : String) :
    strictValidatorMatches (some v) (some v) = true := by
  simp [strictValidatorMatches]

/-! ## 4. IPC Real-`TaskId` Correlation (`ipc_server.rs` + `main.rs`) -/

/-- Models the desktop engine's active task registry with monotonically allocated IDs. -/
structure EngineRegistry where
  nextId : Nat
  tasks : List TaskId
  deriving Repr

def RegistryInv (reg : EngineRegistry) : Prop :=
  ∀ id ∈ reg.tasks, id < reg.nextId

structure IpcRequestItem where
  autoStart : Bool
  directEligible : Bool
  deriving Repr

/-- Buggy original IPC: fabricated a throwaway `phantomId` outside the engine registry
    before forwarding to `ipc_tx`. -/
theorem buggy_ipc_phantom_id_counterexample :
    let reg : EngineRegistry := { nextId := 1, tasks := [0] }
    let phantomId : TaskId := 999
    phantomId ∉ reg.tasks := by
  decide

/-- Fixed `oneshot`-correlated IPC handler mirroring `src-tauri/src/main.rs::handle_ipc_inbound`. -/
def handleIpcBatch (reg : EngineRegistry) : List IpcRequestItem → EngineRegistry × List TaskId
  | [] => (reg, [])
  | item :: rest =>
    if item.autoStart && item.directEligible then
      let realId := reg.nextId
      let reg1 : EngineRegistry := { nextId := reg.nextId + 1, tasks := realId :: reg.tasks }
      let (regFinal, tailIds) := handleIpcBatch reg1 rest
      (regFinal, realId :: tailIds)
    else
      handleIpcBatch reg rest

theorem handleIpcBatch_preserves_inv (reg : EngineRegistry) (hinv : RegistryInv reg)
    (items : List IpcRequestItem) :
    let res := handleIpcBatch reg items
    RegistryInv res.1 ∧
    reg.nextId ≤ res.1.nextId ∧
    (∀ id ∈ reg.tasks, id ∈ res.1.tasks) ∧
    (∀ id ∈ res.2, id ∈ res.1.tasks ∧ reg.nextId ≤ id) := by
  induction items generalizing reg with
  | nil =>
    refine ⟨hinv, Nat.le_refl _, fun _ h => h, fun _ h => by simp [handleIpcBatch] at h⟩
  | cons item rest ih =>
    unfold handleIpcBatch
    dsimp only
    split
    · let reg1 : EngineRegistry := { nextId := reg.nextId + 1, tasks := reg.nextId :: reg.tasks }
      have hinv1 : RegistryInv reg1 := by
        intro k hk
        simp only [reg1, List.mem_cons] at hk
        change k < reg.nextId + 1
        rcases hk with rfl | hold
        · exact Nat.lt_succ_self reg.nextId
        · exact Nat.lt_trans (hinv k hold) (Nat.lt_succ_self reg.nextId)
      have hsub := ih reg1 hinv1
      rcases hsub with ⟨hinvF, hleF, hpresF, hgenF⟩
      refine ⟨hinvF, ?_, ?_, ?_⟩
      · change reg.nextId ≤ (handleIpcBatch reg1 rest).1.nextId
        have h1 : reg.nextId + 1 ≤ (handleIpcBatch reg1 rest).1.nextId := hleF
        exact Nat.le_trans (Nat.le_succ reg.nextId) h1
      · intro k hk
        exact hpresF k (List.mem_cons_of_mem reg.nextId hk)
      · intro k hk
        simp only [List.mem_cons] at hk
        rcases hk with rfl | htail
        · exact ⟨hpresF reg.nextId (List.mem_cons_self ..), Nat.le_refl _⟩
        · have ⟨hm, hge⟩ := hgenF k htail
          have hge' : reg.nextId + 1 ≤ k := hge
          exact ⟨hm, Nat.le_trans (Nat.le_succ reg.nextId) hge'⟩
    · exact ih reg hinv

/-- **IPC Genuine `TaskId` Correlation Theorem**: Every `TaskId` returned in
    `NmhResponse::Accepted.task_ids` is guaranteed to exist in the desktop engine's real
    task registry (zero phantom/fabricated IDs). -/
theorem ipc_accepted_ids_genuine (reg : EngineRegistry) (hinv : RegistryInv reg)
    (items : List IpcRequestItem) :
    let (regFinal, acceptedIds) := handleIpcBatch reg items
    ∀ id ∈ acceptedIds, id ∈ regFinal.tasks := by
  have h := handleIpcBatch_preserves_inv reg hinv items
  intro id hid
  exact (h.2.2.2 id hid).1

/-- Every `TaskId` returned in an `EnqueueBatch` response is pairwise distinct (no duplicates). -/
theorem ipc_accepted_ids_nodup (reg : EngineRegistry) (hinv : RegistryInv reg)
    (items : List IpcRequestItem) :
    (handleIpcBatch reg items).2.Nodup := by
  induction items generalizing reg with
  | nil => simp [handleIpcBatch]
  | cons item rest ih =>
    unfold handleIpcBatch
    dsimp only
    split
    · let reg1 : EngineRegistry := { nextId := reg.nextId + 1, tasks := reg.nextId :: reg.tasks }
      have hinv1 : RegistryInv reg1 := by
        intro k hk
        simp only [reg1, List.mem_cons] at hk
        change k < reg.nextId + 1
        rcases hk with rfl | hold
        · exact Nat.lt_succ_self reg.nextId
        · exact Nat.lt_trans (hinv k hold) (Nat.lt_succ_self reg.nextId)
      have hnd := ih reg1 hinv1
      have hsub := handleIpcBatch_preserves_inv reg1 hinv1 rest
      rw [List.nodup_cons]
      refine ⟨?_, hnd⟩
      intro hmem
      have hge : reg.nextId + 1 ≤ reg.nextId := (hsub.2.2.2 reg.nextId hmem).2
      exact Nat.not_succ_le_self reg.nextId hge
    · exact ih reg hinv

end TdmFormal.TaskLifecycle
