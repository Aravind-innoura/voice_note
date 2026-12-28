/-!
Tamper evidence of the statement ledger (`append` and `verify` in src/store.rs).

`h prev entry` stands for the SHA-256 of an entry together with the previous hash.
SHA-256 is not truly injective: `inj` and `fresh` are the usual assumption that nobody
can find a collision, or an entry that hashes to the all-zero genesis value.

What it says: if two ledgers end in the same head hash, they are the same ledger. So a
copy of the head kept elsewhere exposes any edit, insertion, removal or reordering.
-/
variable {H E : Type}

/-- Head hash of a ledger, newest entry first. -/
def head (h : H → E → H) (genesis : H) : List E → H
  | [] => genesis
  | e :: older => h (head h genesis older) e

theorem same_head_same_ledger (h : H → E → H) (genesis : H)
    (inj : ∀ p q a b, h p a = h q b → p = q ∧ a = b)
    (fresh : ∀ p a, h p a ≠ genesis) :
    ∀ l₁ l₂ : List E, head h genesis l₁ = head h genesis l₂ → l₁ = l₂
  | [], [], _ => rfl
  | [], b :: l₂, eq => absurd eq.symm (fresh _ b)
  | a :: l₁, [], eq => absurd eq (fresh _ a)
  | a :: l₁, b :: l₂, eq => by
    obtain ⟨hp, hab⟩ := inj _ _ _ _ eq
    rw [hab, same_head_same_ledger h genesis inj fresh l₁ l₂ hp]
