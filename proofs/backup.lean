/-!
Why a backup can be used at any moment (`run` in src/backup.rs).

The backup holds files, and a log that names the files it needs. A run makes three kinds
of steps, in this order: it adds files, it puts the new log in place, and it removes
files that the new log does not name. The power, or the network, can fail after any step.

The theorem says: if the backup was whole before (every file that its log names is
there), it is whole after any first part of the steps.
-/

structure Backup (F : Type) where
  files : F → Prop
  log : F → Prop

inductive Step (F : Type) where
  | add (f : F)
  | replaceLog (log : F → Prop)
  | remove (f : F)

variable {F : Type}

def Backup.whole (b : Backup F) : Prop := ∀ f, b.log f → b.files f

def step (b : Backup F) : Step F → Backup F
  | .add f => { b with files := fun g => b.files g ∨ g = f }
  | .replaceLog l => { b with log := l }
  | .remove f => { b with files := fun g => b.files g ∧ g ≠ f }

def run (b : Backup F) (steps : List (Step F)) : Backup F := steps.foldl step b

theorem adding (new : List F) (b : Backup F) :
    (run b (new.map .add)).log = b.log ∧
    ∀ g, (run b (new.map .add)).files g ↔ b.files g ∨ g ∈ new := by
  induction new generalizing b with
  | nil => simp [run]
  | cons f rest ih =>
    have h := ih (step b (.add f))
    simp only [run, List.map, List.foldl] at h ⊢
    refine ⟨h.1, fun g => ?_⟩
    rw [h.2 g]
    simp [step, or_assoc]

theorem removing (old : List F) (b : Backup F) (whole : b.whole)
    (unnamed : ∀ f ∈ old, ¬ b.log f) : (run b (old.map .remove)).whole := by
  induction old generalizing b with
  | nil => exact whole
  | cons f rest ih =>
    apply ih (step b (.remove f))
    · intro g named
      exact ⟨whole g named, fun same => unnamed f (by simp) (same ▸ named)⟩
    · intro g there
      exact unnamed g (by simp [there])

/-- `added`, `log` and `removed` are the parts of a run that were done. The new log is
only put in place after all the files it names were added or already there. -/
theorem always_whole (b : Backup F) (whole : b.whole) (new : List F) (log : F → Prop)
    (named : ∀ f, log f → b.files f ∨ f ∈ new) (old : List F) (unnamed : ∀ f ∈ old, ¬ log f) :
    (∀ added, added <+: new → (run b (added.map .add)).whole) ∧
    (∀ removed, removed <+: old →
      (run b (new.map .add ++ .replaceLog log :: removed.map .remove)).whole) := by
  constructor
  · intro added _ f inLog
    have h := adding added b
    rw [h.1] at inLog
    exact (h.2 f).mpr (.inl (whole f inLog))
  · intro removed part
    have h := adding new b
    simp only [run, List.foldl_append, List.foldl] at h ⊢
    apply removing removed
    · intro f inLog
      exact (h.2 f).mpr (named f inLog)
    · intro f there
      exact unnamed f (part.subset there)

/-- The order is needed: with the log first, a run that is cut off names a missing file. -/
example : ∃ b : Backup Nat, b.whole ∧ ¬ (run b [.replaceLog (· = 1)]).whole :=
  ⟨⟨fun _ => False, fun _ => False⟩, fun _ h => h, fun h => h 1 rfl⟩
