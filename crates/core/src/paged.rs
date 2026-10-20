//! Lock-free, append-by-index paged storage for concurrent writers that
//! each own distinct indices.

use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

const PAGE_BITS: u32 = 16;
const PAGE: usize = 1 << PAGE_BITS;
const MAX_PAGES: usize = 1 << 14;

pub struct PagedVec<T: Copy + Default> {
    pages: Box<[AtomicPtr<T>]>,
}

unsafe impl<T: Copy + Default + Send> Send for PagedVec<T> {}
unsafe impl<T: Copy + Default + Send> Sync for PagedVec<T> {}

impl<T: Copy + Default> Default for PagedVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + Default> PagedVec<T> {
    pub fn new() -> Self {
        let mut v = Vec::with_capacity(MAX_PAGES);
        v.resize_with(MAX_PAGES, || AtomicPtr::new(ptr::null_mut()));
        PagedVec { pages: v.into_boxed_slice() }
    }

    #[inline]
    fn page(&self, p: usize) -> *mut T {
        let cur = self.pages[p].load(Ordering::Acquire);
        if !cur.is_null() {
            return cur;
        }
        let fresh: Box<[T]> = vec![T::default(); PAGE].into_boxed_slice();
        let raw = Box::into_raw(fresh) as *mut T;
        match self.pages[p].compare_exchange(ptr::null_mut(), raw, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => raw,
            Err(existing) => {
                unsafe { drop(Box::from_raw(ptr::slice_from_raw_parts_mut(raw, PAGE))) };
                existing
            }
        }
    }

    /// Pointer to the slot at `idx`. Callers must guarantee exclusive access
    /// to that slot while writing.
    #[inline]
    pub fn slot(&self, idx: u32) -> *mut T {
        let i = idx as usize;
        let p = self.page(i >> PAGE_BITS);
        unsafe { p.add(i & (PAGE - 1)) }
    }

    #[inline]
    pub fn write(&self, idx: u32, v: T) {
        unsafe { *self.slot(idx) = v };
    }

    /// Copies the first `len` elements into a contiguous vector.
    pub fn to_vec(&self, len: usize) -> Vec<T> {
        let mut out: Vec<T> = Vec::with_capacity(len);
        let mut done = 0;
        let mut p = 0;
        while done < len {
            let take = (len - done).min(PAGE);
            let ptr = self.pages[p].load(Ordering::Acquire);
            if ptr.is_null() {
                out.extend(std::iter::repeat_n(T::default(), take));
            } else {
                out.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, take) });
            }
            done += take;
            p += 1;
        }
        out
    }
}

impl<T: Copy + Default> Drop for PagedVec<T> {
    fn drop(&mut self) {
        for p in self.pages.iter() {
            let raw = p.load(Ordering::Acquire);
            if !raw.is_null() {
                unsafe { drop(Box::from_raw(ptr::slice_from_raw_parts_mut(raw, PAGE))) };
            }
        }
    }
}
