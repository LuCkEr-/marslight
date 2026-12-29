//! Memory for the pictures that the window reads from the CPU. The allocator
//! returns blocks of this size to the system, so without a pool every picture
//! would pay for the page faults and the zeroing of a new one.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// Buffers that lie ready. Up to three more are in use: one waits for the
/// window, one is on screen and one is on its way out.
const SPARE: usize = 2;

type Spares = Mutex<Vec<Vec<u8>>>;

fn lock(spares: &Spares) -> MutexGuard<'_, Vec<Vec<u8>>> {
    spares.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Gives the memory of an earlier picture another length if it needs one. The
/// old block goes back to the system, so a smaller picture does not keep it.
pub(super) fn fit(rgba: &mut Vec<u8>, length: usize) {
    if rgba.len() != length {
        *rgba = vec![0; length];
    }
}

/// Owned by one decoder. Its memory goes with it, except for the pictures
/// that are still in use.
#[derive(Default)]
pub struct PicturePool(Arc<Spares>);

impl PicturePool {
    /// `write` gets the memory of some earlier picture. It has to bring it to
    /// the right length and set every byte.
    pub fn fill<E>(
        &self,
        write: impl FnOnce(&mut Vec<u8>) -> Result<(), E>,
    ) -> Result<PooledPixels, E> {
        let mut pixels = PooledPixels {
            rgba: lock(&self.0).pop().unwrap_or_default(),
            pool: Arc::downgrade(&self.0),
        };
        write(&mut pixels.rgba)?;
        Ok(pixels)
    }
}

/// RGBA8 pixels whose memory returns to the decoder when they are dropped.
#[derive(Debug)]
pub struct PooledPixels {
    rgba: Vec<u8>,
    pool: Weak<Spares>,
}

impl PooledPixels {
    /// Keeps the memory from returning to the decoder.
    pub(super) fn into_vec(mut self) -> Vec<u8> {
        std::mem::take(&mut self.rgba)
    }
}

impl AsRef<[u8]> for PooledPixels {
    fn as_ref(&self) -> &[u8] {
        &self.rgba
    }
}

impl PartialEq for PooledPixels {
    fn eq(&self, other: &Self) -> bool {
        self.rgba == other.rgba
    }
}

impl Eq for PooledPixels {}

impl Drop for PooledPixels {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.upgrade()
            && !self.rgba.is_empty()
        {
            let mut spares = lock(&pool);
            if spares.len() < SPARE {
                spares.push(std::mem::take(&mut self.rgba));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture of this many bytes, and where its memory is.
    fn picture(pool: &PicturePool, length: usize) -> (PooledPixels, *const u8) {
        let pixels = pool
            .fill(|rgba| {
                fit(rgba, length);
                Ok::<_, ()>(())
            })
            .unwrap();
        let at = pixels.as_ref().as_ptr();
        (pixels, at)
    }

    #[test]
    fn a_picture_gets_the_memory_of_one_that_nobody_uses_any_more() {
        let pool = PicturePool::default();
        let (first, at) = picture(&pool, 64);
        let (second, other) = picture(&pool, 64);
        assert_ne!(at, other, "the first one is still in use");
        drop(first);
        assert_eq!(picture(&pool, 64).1, at);
        // A failed conversion does not cost a buffer either.
        assert_eq!(pool.fill(|_| Err("damaged")).unwrap_err(), "damaged");
        assert_eq!(lock(&pool.0).len(), 1);
        assert_eq!(second.into_vec().len(), 64);
        assert_eq!(lock(&pool.0).len(), 1);
    }

    #[test]
    fn a_pool_stays_small_and_forgets_old_sizes() {
        let pool = PicturePool::default();
        for length in [64, 256, 16] {
            let used: Vec<_> = (0..8).map(|_| picture(&pool, length).0).collect();
            assert!(used.iter().all(|pixels| pixels.as_ref().len() == length));
            drop(used);
            assert_eq!(lock(&pool.0).len(), SPARE);
        }
        let sizes: Vec<_> = lock(&pool.0).iter().map(Vec::len).collect();
        assert_eq!(sizes, [16; SPARE]);
    }

    #[test]
    fn pictures_outlive_their_decoder_and_leave_nothing_behind() {
        let pool = PicturePool::default();
        let (pixels, _) = picture(&pool, 64);
        let spares = Arc::downgrade(&pool.0);
        drop(pool);
        assert_eq!(pixels.as_ref(), [0; 64]);
        drop(pixels);
        assert!(spares.upgrade().is_none());
    }
}
