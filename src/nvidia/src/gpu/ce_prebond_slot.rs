//! Slot table that carries a GV100 prebond outcome from adapter start to the CE step.
//!
//! Only an attempted write occupies a slot. No slot means [`Gv100CePrebond::NotWritten`].
//! A pci is published, taken, and cleared by one bring-up at a time.

use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use super::nvlink_gv100::Gv100CePrebond;

const KIND_WROTE: u8 = 2;
const KIND_FAILED: u8 = 3;

/// One PCI function's attempted prebond outcome. A zero `pci` is an empty slot.
pub struct Gv100CePrebondSlot {
    pci: AtomicUsize,
    kind: AtomicU8,
}

impl Gv100CePrebondSlot {
    /// A free slot. A function, not a `const` item: each call is its own atomics.
    pub const fn empty() -> Self {
        Self {
            pci: AtomicUsize::new(0),
            kind: AtomicU8::new(0),
        }
    }
}

/// What [`note_gv100_ce_prebond`] did with an outcome.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gv100CePrebondNote {
    /// Nothing to remember. No slot was taken.
    Vacant,
    /// The attempted outcome is in a slot.
    Stored,
    /// The outcome table is full. [`take_gv100_ce_prebond`] reports
    /// [`Gv100CePrebond::Unstored`] for this pci.
    Lost,
    /// The outcome table and the lost list are both full. The start must fail now:
    /// a later take would otherwise look like [`Gv100CePrebond::NotWritten`].
    Rejected,
}

/// Drop any note or lost mark for `pci`. A null key does nothing.
pub fn clear_gv100_ce_prebond(slots: &[Gv100CePrebondSlot], lost: &[AtomicUsize], pci: usize) {
    if pci == 0 {
        return;
    }
    let _ = release_slot(slots, pci);
    let _ = release_lost(lost, pci);
}

/// Remember an attempted write. [`Gv100CePrebond::NotWritten`] does not take a slot.
pub fn note_gv100_ce_prebond(
    slots: &[Gv100CePrebondSlot],
    lost: &[AtomicUsize],
    pci: usize,
    outcome: Gv100CePrebond,
) -> Gv100CePrebondNote {
    if !outcome.attempted() {
        return Gv100CePrebondNote::Vacant;
    }
    let Some(kind) = kind_code(outcome) else {
        return Gv100CePrebondNote::Rejected;
    };
    if pci == 0 {
        return Gv100CePrebondNote::Rejected;
    }
    if store_outcome(slots, pci, kind) {
        let _ = release_lost(lost, pci);
        return Gv100CePrebondNote::Stored;
    }
    if plant_lost(lost, pci) {
        Gv100CePrebondNote::Lost
    } else {
        Gv100CePrebondNote::Rejected
    }
}

/// The note stored for `pci`, then freed. No note is [`Gv100CePrebond::NotWritten`].
/// A lost mark is [`Gv100CePrebond::Unstored`], not [`Gv100CePrebond::NotWritten`].
pub fn take_gv100_ce_prebond(
    slots: &[Gv100CePrebondSlot],
    lost: &[AtomicUsize],
    pci: usize,
) -> Gv100CePrebond {
    if pci == 0 {
        return Gv100CePrebond::NotWritten;
    }
    if let Some(kind) = release_slot(slots, pci) {
        let _ = release_lost(lost, pci);
        return decode_kind(kind);
    }
    if release_lost(lost, pci) {
        Gv100CePrebond::Unstored
    } else {
        Gv100CePrebond::NotWritten
    }
}

/// An unstored attempt must not enter runtime hold, even when bring-up itself succeeded
/// or the map happens to match. A stored write is checked separately.
#[must_use]
pub fn gv100_ce_prebond_blocks_hold(prebond: Gv100CePrebond) -> bool {
    matches!(prebond, Gv100CePrebond::Unstored)
}

/// `true` when an attempted write was not stored and not even marked lost.
/// The start has to fail before the CE step, or a take looks like "not written".
#[must_use]
pub fn gv100_ce_prebond_note_rejects_start(
    outcome: Gv100CePrebond,
    note: Gv100CePrebondNote,
) -> bool {
    outcome.attempted() && !matches!(note, Gv100CePrebondNote::Stored | Gv100CePrebondNote::Lost)
}

fn kind_code(outcome: Gv100CePrebond) -> Option<u8> {
    match outcome {
        Gv100CePrebond::Wrote => Some(KIND_WROTE),
        Gv100CePrebond::WriteFailed => Some(KIND_FAILED),
        Gv100CePrebond::NotWritten | Gv100CePrebond::Unstored => None,
    }
}

fn decode_kind(kind: u8) -> Gv100CePrebond {
    match kind {
        KIND_WROTE => Gv100CePrebond::Wrote,
        KIND_FAILED => Gv100CePrebond::WriteFailed,
        _ => Gv100CePrebond::NotWritten,
    }
}

fn store_outcome(slots: &[Gv100CePrebondSlot], pci: usize, kind: u8) -> bool {
    let mut index = 0;
    while index < slots.len() {
        let Some(slot) = slots.get(index) else {
            break;
        };
        if slot.pci.load(Ordering::Acquire) == pci {
            slot.kind.store(kind, Ordering::Release);
            return true;
        }
        index = index.saturating_add(1);
    }
    index = 0;
    while index < slots.len() {
        let Some(slot) = slots.get(index) else {
            break;
        };
        match slot
            .pci
            .compare_exchange(0, pci, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {
                slot.kind.store(kind, Ordering::Release);
                return true;
            }
            Err(found) if found == pci => {
                slot.kind.store(kind, Ordering::Release);
                return true;
            }
            Err(_) => {}
        }
        index = index.saturating_add(1);
    }
    false
}

fn plant_lost(lost: &[AtomicUsize], pci: usize) -> bool {
    let mut index = 0;
    while index < lost.len() {
        let Some(slot) = lost.get(index) else {
            break;
        };
        if slot.load(Ordering::Acquire) == pci {
            return true;
        }
        index = index.saturating_add(1);
    }
    index = 0;
    while index < lost.len() {
        let Some(slot) = lost.get(index) else {
            break;
        };
        match slot.compare_exchange(0, pci, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(found) if found == pci => return true,
            Err(_) => {}
        }
        index = index.saturating_add(1);
    }
    false
}

/// Kind is cleared while `pci` still names the owner, then the slot is freed.
/// A later claim publishes its own pci before it stores a kind.
fn release_slot(slots: &[Gv100CePrebondSlot], pci: usize) -> Option<u8> {
    let mut index = 0;
    while index < slots.len() {
        let Some(slot) = slots.get(index) else {
            break;
        };
        if slot.pci.load(Ordering::Acquire) == pci {
            let kind = slot.kind.swap(0, Ordering::AcqRel);
            if slot
                .pci
                .compare_exchange(pci, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(kind);
            }
            return None;
        }
        index = index.saturating_add(1);
    }
    None
}

fn release_lost(lost: &[AtomicUsize], pci: usize) -> bool {
    let mut found = false;
    let mut index = 0;
    while index < lost.len() {
        let Some(slot) = lost.get(index) else {
            break;
        };
        if slot
            .compare_exchange(pci, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            found = true;
        }
        index = index.saturating_add(1);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::{
        clear_gv100_ce_prebond, gv100_ce_prebond_blocks_hold, gv100_ce_prebond_note_rejects_start,
        note_gv100_ce_prebond, take_gv100_ce_prebond, Gv100CePrebondNote, Gv100CePrebondSlot,
    };
    use crate::gpu::nvlink_gv100::{
        gv100_ce_skipped_after_prebond, Gv100CePrebond, GV100_CE_AUTOCONFIG,
    };
    use crate::gpu::registers::RegisterIo;
    use core::sync::atomic::AtomicUsize;
    use nv_rs_abi::NvStatus;

    fn slots<const N: usize>() -> [Gv100CePrebondSlot; N] {
        [const { Gv100CePrebondSlot::empty() }; N]
    }

    fn lost<const N: usize>() -> [AtomicUsize; N] {
        [const { AtomicUsize::new(0) }; N]
    }

    struct MapReads {
        reads: u32,
    }

    impl RegisterIo for MapReads {
        fn read32(&mut self, _offset: u32) -> Result<u32, NvStatus> {
            self.reads = self.reads.saturating_add(1);
            Ok(0)
        }
        fn write32(&mut self, _offset: u32, _value: u32) -> Result<(), NvStatus> {
            Ok(())
        }
    }

    #[test]
    fn exhausted_attempt_fails_the_ce_step_instead_of_not_written() {
        let table = slots::<1>();
        let lost = lost::<1>();
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x10, Gv100CePrebond::Wrote),
            Gv100CePrebondNote::Stored
        );
        let noted = note_gv100_ce_prebond(&table, &lost, 0x20, Gv100CePrebond::Wrote);
        assert_eq!(noted, Gv100CePrebondNote::Lost);
        assert!(!gv100_ce_prebond_note_rejects_start(
            Gv100CePrebond::Wrote,
            noted
        ));
        let taken = take_gv100_ce_prebond(&table, &lost, 0x20);
        assert_ne!(taken, Gv100CePrebond::NotWritten);
        assert_eq!(taken, Gv100CePrebond::Unstored);
        assert!(gv100_ce_prebond_blocks_hold(taken));
        let mut regs = MapReads { reads: 0 };
        assert_eq!(
            gv100_ce_skipped_after_prebond(&mut regs, taken, &GV100_CE_AUTOCONFIG[0]),
            Err(NvStatus(0x40))
        );
        assert_eq!(regs.reads, 0, "an unstored attempt is not a map check");
        // The one outcome slot still belongs to the first pci.
        assert_eq!(
            take_gv100_ce_prebond(&table, &lost, 0x10),
            Gv100CePrebond::Wrote
        );
    }

    #[test]
    fn a_note_that_cannot_be_recorded_at_all_rejects_the_start() {
        let table = slots::<1>();
        let lost = lost::<1>();
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x10, Gv100CePrebond::Wrote),
            Gv100CePrebondNote::Stored
        );
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x20, Gv100CePrebond::WriteFailed),
            Gv100CePrebondNote::Lost
        );
        let noted = note_gv100_ce_prebond(&table, &lost, 0x30, Gv100CePrebond::Wrote);
        assert_eq!(noted, Gv100CePrebondNote::Rejected);
        assert!(gv100_ce_prebond_note_rejects_start(
            Gv100CePrebond::Wrote,
            noted
        ));
        // Nothing was planted, so a take is NotWritten. The start must have stopped.
        assert_eq!(
            take_gv100_ce_prebond(&table, &lost, 0x30),
            Gv100CePrebond::NotWritten
        );
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0, Gv100CePrebond::Wrote),
            Gv100CePrebondNote::Rejected
        );
    }

    #[test]
    fn not_written_uses_no_slot() {
        let table = slots::<1>();
        let lost = lost::<1>();
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x10, Gv100CePrebond::NotWritten),
            Gv100CePrebondNote::Vacant
        );
        assert!(!gv100_ce_prebond_note_rejects_start(
            Gv100CePrebond::NotWritten,
            Gv100CePrebondNote::Vacant
        ));
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x20, Gv100CePrebond::WriteFailed),
            Gv100CePrebondNote::Stored
        );
        assert_eq!(
            take_gv100_ce_prebond(&table, &lost, 0x10),
            Gv100CePrebond::NotWritten
        );
        assert_eq!(
            take_gv100_ce_prebond(&table, &lost, 0x20),
            Gv100CePrebond::WriteFailed
        );
    }

    #[test]
    fn a_new_start_does_not_pick_up_a_stale_slot() {
        let table = slots::<1>();
        let lost = lost::<1>();
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x10, Gv100CePrebond::Wrote),
            Gv100CePrebondNote::Stored
        );
        clear_gv100_ce_prebond(&table, &lost, 0x10);
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x10, Gv100CePrebond::NotWritten),
            Gv100CePrebondNote::Vacant
        );
        assert_eq!(
            take_gv100_ce_prebond(&table, &lost, 0x10),
            Gv100CePrebond::NotWritten
        );

        // The only outcome slot is held by someone else, so this pci is lost.
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x20, Gv100CePrebond::Wrote),
            Gv100CePrebondNote::Stored
        );
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x10, Gv100CePrebond::Wrote),
            Gv100CePrebondNote::Lost
        );
        clear_gv100_ce_prebond(&table, &lost, 0x10);
        assert_eq!(
            take_gv100_ce_prebond(&table, &lost, 0x10),
            Gv100CePrebond::NotWritten
        );
        // Clearing freed nothing in the outcome table (that slot is 0x20's). A
        // third pci still cannot take an outcome slot.
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x30, Gv100CePrebond::Wrote),
            Gv100CePrebondNote::Lost
        );
    }

    #[test]
    fn clear_frees_a_slot_the_ce_step_did_not_take() {
        let table = slots::<1>();
        let lost = lost::<1>();
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x10, Gv100CePrebond::Wrote),
            Gv100CePrebondNote::Stored
        );
        clear_gv100_ce_prebond(&table, &lost, 0x10);
        assert_eq!(
            note_gv100_ce_prebond(&table, &lost, 0x20, Gv100CePrebond::Wrote),
            Gv100CePrebondNote::Stored
        );
        assert_eq!(
            take_gv100_ce_prebond(&table, &lost, 0x10),
            Gv100CePrebond::NotWritten
        );
        assert_eq!(
            take_gv100_ce_prebond(&table, &lost, 0x20),
            Gv100CePrebond::Wrote
        );
    }

    #[test]
    fn a_stored_write_does_not_block_hold_on_its_own() {
        assert!(!gv100_ce_prebond_blocks_hold(Gv100CePrebond::NotWritten));
        assert!(!gv100_ce_prebond_blocks_hold(Gv100CePrebond::Wrote));
        assert!(!gv100_ce_prebond_blocks_hold(Gv100CePrebond::WriteFailed));
        assert!(gv100_ce_prebond_blocks_hold(Gv100CePrebond::Unstored));
    }
}
