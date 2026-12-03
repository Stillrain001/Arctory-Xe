//! Scalar resolution evidence scoped to a synchronous, observed FFX call.
//! The original path alone decides if and when a texture is resolved.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

static REQUESTED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Default)]
pub struct Resolution {
    pub first_serial: Option<u64>,
    pub ambiguous: bool,
}

#[derive(Default)]
struct Dispatch {
    guests: [usize; 7],
    resolutions: [Resolution; 7],
}

thread_local! {
    static CURRENT: RefCell<Option<Dispatch>> = const { RefCell::new(None) };
}

/// Correlate only exact addresses during this call on this thread.
/// A resolution proves the lookup, and leaves use, lifetime and subresource unknown.
pub fn observe<T>(guests: Option<[usize; 7]>, original: impl FnOnce() -> T) -> (T, [Resolution; 7]) {
    struct Restore(Option<Dispatch>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = CURRENT.try_with(|current| current.replace(self.0.take()));
        }
    }

    if guests.is_some() && !REQUESTED.load(Relaxed) {
        REQUESTED.store(true, Relaxed);
    }
    let Ok(previous) = CURRENT.try_with(|current| current.replace(guests.map(|guests| Dispatch { guests, ..Dispatch::default() }))) else {
        return (original(), [Resolution::default(); 7]);
    };
    let _restore = Restore(previous);
    let result = original();
    let evidence = CURRENT.with(|current| current.take()).map_or_else(
        || [Resolution::default(); 7],
        |current| current.resolutions,
    );
    (result, evidence)
}

pub(crate) fn resolved(guest: usize, serial: u64) {
    if !REQUESTED.load(Relaxed) || guest == 0 || serial == 0 {
        return;
    }
    let _ = CURRENT.try_with(|current| {
        let Ok(mut current) = current.try_borrow_mut() else { return };
        let Some(current) = current.as_mut() else { return };
        for (index, &address) in current.guests.iter().enumerate() {
            if address == guest {
                let resolution = &mut current.resolutions[index];
                if let Some(first) = resolution.first_serial {
                    resolution.ambiguous |= first != serial;
                } else {
                    resolution.first_serial = Some(serial);
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_exact_addresses_during_the_original_call() {
        resolved(4, 100);
        let (result, slots) = observe(Some([4, 0, 8, 4, 0, 0, 99]), || {
            resolved(4, 100);
            resolved(4, 101);
            resolved(0, 202);
            let (_, nested) = observe(Some([4, 8, 0, 0, 0, 0, 0]), || resolved(4, 200));
            assert_eq!(nested[0].first_serial, Some(200));
            assert!(nested[1].first_serial.is_none());
            std::thread::spawn(|| resolved(8, 300)).join().unwrap();
            let _ = observe(None, || resolved(99, 900));
            resolved(99, 400);
            u32::MAX
        });
        assert_eq!(result, u32::MAX);
        for index in [0, 3] {
            assert_eq!(slots[index].first_serial, Some(100));
            assert!(slots[index].ambiguous);
        }
        for index in [1, 2, 4, 5] {
            assert!(slots[index].first_serial.is_none());
        }
        assert_eq!(slots[6].first_serial, Some(400));
        assert!(!slots[6].ambiguous);
        let (_, fresh) = observe(Some([4; 7]), || {});
        assert!(fresh.iter().all(|slot| slot.first_serial.is_none()));
    }
}
