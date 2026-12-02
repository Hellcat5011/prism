//! Memory for secrets: page-aligned, locked in RAM (never swapped), left out of core dumps and
//! of forked children, and wiped before it is returned to the system.
//!
//! Each buffer has a fixed capacity chosen up front (it never moves, so no copy of a secret is
//! left behind by a reallocation). Locking can fail when the RLIMIT_MEMLOCK budget (often
//! 8 MiB) is spent; the buffer is still used, wiped and kept out of dumps, as gnome-keyring
//! does, and `lock_failures` counts it.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};

use zeroize::Zeroize;

static LOCK_FAILURES: AtomicUsize = AtomicUsize::new(0);

/// How many buffers could not be locked in RAM so far.
pub fn lock_failures() -> usize {
    LOCK_FAILURES.load(Ordering::Relaxed)
}

fn page() -> usize {
    static PAGE: AtomicUsize = AtomicUsize::new(0);
    let p = PAGE.load(Ordering::Relaxed);
    if p != 0 {
        return p;
    }
    let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    let p = if p > 0 { p as usize } else { 4096 };
    PAGE.store(p, Ordering::Relaxed);
    p
}

pub struct SecureVec {
    ptr: NonNull<u8>,
    len: usize,
    cap: usize,
    /// Bytes mapped (0 = nothing mapped, for capacity 0).
    mapped: usize,
    locked: bool,
}

// The buffer is owned memory like a Vec's.
unsafe impl Send for SecureVec {}
unsafe impl Sync for SecureVec {}

impl SecureVec {
    pub fn with_capacity(cap: usize) -> SecureVec {
        if cap == 0 {
            return SecureVec { ptr: NonNull::dangling(), len: 0, cap: 0, mapped: 0, locked: false };
        }
        let pg = page();
        let mapped = cap.div_ceil(pg) * pg;
        let p = unsafe { libc::mmap(std::ptr::null_mut(), mapped, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
        if p == libc::MAP_FAILED {
            std::alloc::handle_alloc_error(std::alloc::Layout::from_size_align(mapped, pg).expect("layout"));
        }
        unsafe {
            libc::madvise(p, mapped, libc::MADV_DONTDUMP);
            libc::madvise(p, mapped, libc::MADV_WIPEONFORK);
        }
        let locked = unsafe { libc::mlock(p, mapped) } == 0;
        if !locked {
            LOCK_FAILURES.fetch_add(1, Ordering::Relaxed);
        }
        SecureVec { ptr: NonNull::new(p as *mut u8).expect("mmap gave null"), len: 0, cap, mapped, locked }
    }

    pub fn from_slice(b: &[u8]) -> SecureVec {
        let mut v = SecureVec::with_capacity(b.len());
        v.extend_from_slice(b).expect("capacity");
        v
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Append; fails (changing nothing) past the capacity.
    pub fn extend_from_slice(&mut self, b: &[u8]) -> Result<(), CapacityError> {
        if b.len() > self.cap - self.len {
            return Err(CapacityError);
        }
        if !b.is_empty() {
            unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), self.ptr.as_ptr().add(self.len), b.len()) };
            self.len += b.len();
        }
        Ok(())
    }

    /// Shorten, wiping what is cut off.
    pub fn truncate(&mut self, len: usize) {
        if len < self.len {
            self[len..].zeroize();
            self.len = len;
        }
    }
}

#[derive(Debug)]
pub struct CapacityError;

impl Drop for SecureVec {
    fn drop(&mut self) {
        if self.mapped == 0 {
            return;
        }
        unsafe {
            std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.mapped).zeroize();
            if self.locked {
                libc::munlock(self.ptr.as_ptr() as *const libc::c_void, self.mapped);
            }
            libc::munmap(self.ptr.as_ptr() as *mut libc::c_void, self.mapped);
        }
    }
}

impl Deref for SecureVec {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for SecureVec {
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl AsRef<[u8]> for SecureVec {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl AsMut<[u8]> for SecureVec {
    fn as_mut(&mut self) -> &mut [u8] {
        self
    }
}

impl Clone for SecureVec {
    fn clone(&self) -> SecureVec {
        SecureVec::from_slice(self)
    }
}

impl PartialEq for SecureVec {
    /// Constant time for equal lengths.
    fn eq(&self, other: &SecureVec) -> bool {
        self.len == other.len && self.iter().zip(other.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }
}

impl fmt::Debug for SecureVec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} secret bytes>", self.len)
    }
}

impl chacha20poly1305::aead::Buffer for SecureVec {
    fn extend_from_slice(&mut self, other: &[u8]) -> chacha20poly1305::aead::Result<()> {
        SecureVec::extend_from_slice(self, other).map_err(|_| chacha20poly1305::aead::Error)
    }

    fn truncate(&mut self, len: usize) {
        SecureVec::truncate(self, len)
    }
}

/// Working memory too large to lock in RAM (Argon2's 256 MiB would spend the whole
/// RLIMIT_MEMLOCK budget): page-aligned, zero-filled, left out of core dumps and forked
/// children, and wiped before it is returned. It may be swapped.
pub struct Scratch {
    ptr: NonNull<u8>,
    len: usize,
}

unsafe impl Send for Scratch {}

impl Scratch {
    pub fn new(len: usize) -> Scratch {
        let pg = page();
        let len = len.max(1).div_ceil(pg) * pg;
        let p = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0) };
        if p == libc::MAP_FAILED {
            std::alloc::handle_alloc_error(std::alloc::Layout::from_size_align(len, pg).expect("layout"));
        }
        unsafe {
            libc::madvise(p, len, libc::MADV_DONTDUMP);
            libc::madvise(p, len, libc::MADV_WIPEONFORK);
        }
        Scratch { ptr: NonNull::new(p as *mut u8).expect("mmap gave null"), len }
    }

    /// The memory as `n` values of `T`.
    ///
    /// # Safety
    /// `T` must be valid for any bytes (plain integers), with an alignment of at most a page,
    /// and `n * size_of::<T>()` must fit in the length asked for.
    pub unsafe fn as_mut_slice_of<T>(&mut self, n: usize) -> &mut [T] {
        assert!(n * std::mem::size_of::<T>() <= self.len && std::mem::align_of::<T>() <= page());
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr() as *mut T, n) }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        unsafe {
            std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len).zeroize();
            libc::munmap(self.ptr.as_ptr() as *mut libc::c_void, self.len);
        }
    }
}

/// Keep this process's memory out of core dumps and away from debuggers of the same user
/// (`PR_SET_DUMPABLE` 0 also blocks ptrace by non-root processes).
pub fn harden_process() {
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
        let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        libc::setrlimit(libc::RLIMIT_CORE, &none);
        libc::umask(0o077);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_to_capacity_only() {
        let mut v = SecureVec::with_capacity(5);
        v.extend_from_slice(b"abc").unwrap();
        v.extend_from_slice(b"de").unwrap();
        assert!(v.extend_from_slice(b"f").is_err());
        assert_eq!(&*v, b"abcde");
        v.truncate(2);
        assert_eq!(&*v, b"ab");
        assert!(v.is_locked());
        let e = SecureVec::with_capacity(0);
        assert!(e.is_empty());
        assert_eq!(SecureVec::from_slice(b"x"), SecureVec::from_slice(b"x"));
        assert_ne!(SecureVec::from_slice(b"x"), SecureVec::from_slice(b"y"));
        assert_eq!(format!("{v:?}"), "<2 secret bytes>");
    }

    #[test]
    fn scratch_is_zeroed_and_not_dumped() {
        let mut s = Scratch::new(3 * 1024);
        let v: &mut [u64] = unsafe { s.as_mut_slice_of(384) };
        assert!(v.iter().all(|x| *x == 0));
        v[383] = 7;
        let addr = v.as_ptr() as usize;
        let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut lines = smaps.lines();
        let mut found = false;
        while let Some(l) = lines.next() {
            let Some((range, _)) = l.split_once(' ') else { continue };
            let Some((a, b)) = range.split_once('-') else { continue };
            let (Ok(a), Ok(b)) = (usize::from_str_radix(a, 16), usize::from_str_radix(b, 16)) else { continue };
            if !(a..b).contains(&addr) {
                continue;
            }
            for l in lines.by_ref() {
                if let Some(f) = l.strip_prefix("VmFlags:") {
                    assert!(f.contains(" dd"), "not marked dont-dump: {f}");
                    found = true;
                    break;
                }
            }
            break;
        }
        assert!(found, "mapping not found in smaps");
    }

    #[test]
    fn locked_and_not_dumped() {
        let v = SecureVec::from_slice(&[1u8; 10_000]);
        let addr = v.as_ptr() as usize;
        let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut lines = smaps.lines();
        let mut found = false;
        while let Some(l) = lines.next() {
            let Some((range, _)) = l.split_once(' ') else { continue };
            let Some((a, b)) = range.split_once('-') else { continue };
            let (Ok(a), Ok(b)) = (usize::from_str_radix(a, 16), usize::from_str_radix(b, 16)) else { continue };
            if !(a..b).contains(&addr) {
                continue;
            }
            for l in lines.by_ref() {
                if let Some(f) = l.strip_prefix("VmFlags:") {
                    assert!(f.contains(" lo"), "not locked: {f}");
                    assert!(f.contains(" dd"), "not marked dont-dump: {f}");
                    found = true;
                    break;
                }
            }
            break;
        }
        assert!(found, "mapping not found in smaps");
    }
}
