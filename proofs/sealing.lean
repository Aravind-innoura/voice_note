/-!
Why the event `statement-sealed` comes last (`write` and `purge` in src/store.rs).

A statement is several events in the log: `parts`, and then `sealed`. A power cut can
keep any first part of them, a prefix. The same holds for erasing: the events are erased
in the order of the log, and a power cut can stop that anywhere.

The theorem says: if `sealed` is among the events that were written, all of them were.
So a statement that counts as sealed is complete. Read "written" as "erased", and it says:
if the last event is erased, the words are too, so a deleted statement is really deleted.

That the log can't be changed unnoticed is not proved here but in Vesdb: see
`consistency_sound` and `receipt_binding` in https://github.com/dhaneshkk/test1_vesdb.
-/

theorem last_means_all {E : Type} (parts : List E) (sealed : E) (only : sealed ∉ parts)
    (done : List E) (cut : done <+: parts ++ [sealed]) (last : sealed ∈ done) :
    done = parts ++ [sealed] := by
  cases List.prefix_concat_iff.mp cut with
  | inl whole => exact whole
  | inr less => exact absurd (less.subset last) only

/-- It is needed: with the sealing event first, one that counts can lack its words. -/
example : ∃ done, done <+: ["sealed", "words"] ∧ "sealed" ∈ done ∧ done ≠ ["sealed", "words"] :=
  ⟨["sealed"], by decide⟩
