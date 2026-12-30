//! The cells a closure captured.

/// Most functions share few variables, so up to three cells are here and more are elsewhere.
/// Compiled code reads this.
#[repr(C)]
pub struct Captures {
    count: u32,
    first: u32,
    rest: Rest,
}

#[repr(C)]
#[derive(Clone, Copy)]
union Rest {
    near: [u32; 2],
    far: *mut u32,
}

const _: () = assert!(size_of::<Captures>() == 16);

impl Captures {
    pub(crate) const NEAR: usize = 3;
    pub(crate) const COUNT_AT: usize = std::mem::offset_of!(Captures, count);
    pub(crate) const NEAR_AT: usize = std::mem::offset_of!(Captures, first);
    pub(crate) const FAR_AT: usize = std::mem::offset_of!(Captures, rest);

    /// `count` cells, each from `cell`.
    #[inline]
    pub(crate) fn of(count: usize, mut cell: impl FnMut(usize) -> u32) -> Self {
        let mut made = Self::default();
        if count > Self::NEAR {
            let cells: Box<[u32]> = (0..count).map(cell).collect();
            made.rest.far = Box::into_raw(cells).cast();
        } else {
            let mut near = [0; Self::NEAR];
            for (index, place) in near.iter_mut().enumerate().take(count) {
                *place = cell(index);
            }
            (made.first, made.rest.near) = (near[0], [near[1], near[2]]);
        }
        made.count = count as u32;
        made
    }
}

impl Default for Captures {
    #[inline]
    fn default() -> Self {
        Self { count: 0, first: 0, rest: Rest { near: [0; 2] } }
    }
}

impl std::ops::Deref for Captures {
    type Target = [u32];

    #[inline]
    fn deref(&self) -> &[u32] {
        let count = self.count as usize;
        // SAFETY: `count` says which way the cells are kept; near ones follow it without a gap.
        unsafe {
            let cells = match count > Self::NEAR {
                true => self.rest.far.cast_const(),
                false => (&raw const *self).cast::<u32>().add(1),
            };
            std::slice::from_raw_parts(cells, count)
        }
    }
}

impl Drop for Captures {
    #[inline]
    fn drop(&mut self) {
        if self.count as usize > Self::NEAR {
            // SAFETY: made from a box of this many, in `of`.
            drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.rest.far, self.count as usize)) });
        }
    }
}

impl Clone for Captures {
    fn clone(&self) -> Self {
        Self::of(self.len(), |index| self[index])
    }
}

impl std::fmt::Debug for Captures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::Captures;

    #[test]
    fn cells_are_the_same_near_and_far() {
        for count in 0..9 {
            let made = Captures::of(count, |index| index as u32 * 7 + 1);
            let again = made.clone();
            drop(made);
            assert_eq!(again.iter().copied().collect::<Vec<_>>(), (0..count as u32).map(|index| index * 7 + 1).collect::<Vec<_>>());
        }
    }
}
