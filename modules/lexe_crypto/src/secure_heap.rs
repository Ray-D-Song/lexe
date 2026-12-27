//! Optional process-wide locked storage for long-lived classic secret keys and
//! DH private exponents. Backend temporaries and values explicitly exported to
//! JS use their own allocators. Counts below describe this pool only.
use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, Mutex, OnceLock},
};

use constant_time::ConstantTimeEq;
use rquickjs::{Ctx, Object, Result};
use zeroize::{Zeroize, Zeroizing};

#[cfg(unix)]
type Storage = memmap2::MmapMut;
#[cfg(not(unix))]
type Storage = Vec<u8>;

struct Pool {
    data: Storage,
    // Disjoint free ranges, coalesced on release. Metadata is outside the pool.
    free: BTreeMap<usize, usize>,
    used: usize,
    min: usize,
}

type Shared = Arc<Mutex<Pool>>;
static POOL: OnceLock<Shared> = OnceLock::new();
static MIN: OnceLock<usize> = OnceLock::new();

pub fn configure(size: usize, min: usize) -> std::result::Result<(), String> {
    if size != 0 && !size.is_power_of_two() || !min.is_power_of_two() {
        return Err("Invalid secure heap size".into());
    }
    let min = min.max(2);
    let min = if size == 0 { min } else { min.min(size) };
    MIN.set(min).map_err(|_| "Secure heap already configured")?;
    if size != 0 {
        #[cfg(not(unix))]
        return Err("Locked secure heap unavailable on this platform".into());
        #[cfg(unix)]
        {
            let pool = Pool::new(size, min).map_err(|e| format!("Cannot lock secure heap: {e}"))?;
            POOL.set(Arc::new(Mutex::new(pool)))
                .map_err(|_| "Secure heap already initialized")?;
        }
    }
    Ok(())
}

pub fn usage<'js>(ctx: Ctx<'js>) -> Result<Object<'js>> {
    let (total, used) = POOL.get().map_or((0, 0), |pool| {
        let pool = pool.lock().unwrap();
        (pool.data.len(), pool.used)
    });
    let result = Object::new(ctx)?;
    result.set("total", total)?;
    result.set("used", used)?;
    result.set("utilization", used as f64 / total as f64)?;
    result.set("min", MIN.get().copied().unwrap_or(2))?;
    Ok(result)
}

impl Pool {
    #[cfg(unix)]
    fn new(size: usize, min: usize) -> std::io::Result<Self> {
        let data = Storage::map_anon(size)?;
        data.lock()?;
        #[cfg(target_os = "linux")]
        data.advise(memmap2::Advice::DontDump)?;
        Ok(Self {
            data,
            free: BTreeMap::from([(0, size)]),
            used: 0,
            min,
        })
    }

    fn store(shared: &Shared, source: &[u8]) -> Option<Slot> {
        let mut pool = shared.lock().unwrap();
        let capacity = source.len().max(pool.min).checked_next_power_of_two()?;
        let (&start, &available) = pool.free.iter().find(|(_, n)| **n >= capacity)?;
        pool.free.remove(&start);
        if available > capacity {
            pool.free.insert(start + capacity, available - capacity);
        }
        pool.data[start..start + source.len()].copy_from_slice(source);
        pool.used += capacity;
        Some(Slot {
            pool: shared.clone(),
            start,
            capacity,
            length: source.len(),
        })
    }
}

struct Slot {
    pool: Shared,
    start: usize,
    length: usize,
    capacity: usize,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut pool = self.pool.lock().unwrap();
        let mut start = self.start;
        let mut end = start + self.capacity;
        pool.data[start..end].zeroize();
        pool.used -= self.capacity;
        if let Some(n) = pool.free.remove(&end) {
            end += n;
        }
        if let Some((&offset, &n)) = pool.free.range(..start).next_back() {
            if offset + n == start {
                pool.free.remove(&offset);
                start = offset;
            }
        }
        pool.free.insert(start, end - start);
    }
}

enum Bytes {
    Ordinary(Zeroizing<Vec<u8>>),
    Locked(Slot),
}

#[derive(Clone)]
pub struct SecretBytes(Arc<Bytes>);

impl fmt::Debug for SecretBytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretBytes([redacted])")
    }
}

impl PartialEq for SecretBytes {
    fn eq(&self, other: &Self) -> bool {
        match (&*self.0, &*other.0) {
            (Bytes::Ordinary(a), Bytes::Ordinary(b)) => bool::from(a.as_slice().ct_eq(b)),
            (Bytes::Locked(a), Bytes::Locked(b)) if Arc::ptr_eq(&a.pool, &b.pool) => {
                let pool = a.pool.lock().unwrap();
                bool::from(
                    pool.data[a.start..a.start + a.length]
                        .ct_eq(&pool.data[b.start..b.start + b.length]),
                )
            },
            _ => false,
        }
    }
}

impl SecretBytes {
    pub fn new(ctx: &Ctx<'_>, bytes: Vec<u8>) -> Result<Self> {
        let bytes = Zeroizing::new(bytes);
        let storage = match POOL.get() {
            Some(pool) if !bytes.is_empty() => match Pool::store(pool, &bytes) {
                Some(slot) => Bytes::Locked(slot),
                None => {
                    return crate::key_object::throw_code_error(
                        ctx,
                        "Error",
                        "ERR_CRYPTO_OPERATION_FAILED",
                        "Secure heap exhausted",
                    )
                },
            },
            _ => Bytes::Ordinary(bytes),
        };
        Ok(Self(Arc::new(storage)))
    }

    pub fn len(&self) -> usize {
        match &*self.0 {
            Bytes::Ordinary(data) => data.len(),
            Bytes::Locked(slot) => slot.length,
        }
    }

    // Do not enter JS or take a second pool lock from the callback.
    pub fn read<T>(&self, f: impl FnOnce(&[u8]) -> T) -> T {
        match &*self.0 {
            Bytes::Ordinary(data) => f(data),
            Bytes::Locked(s) => f(&s.pool.lock().unwrap().data[s.start..s.start + s.length]),
        }
    }

    pub fn to_vec(&self) -> Vec<u8> {
        self.read(<[u8]>::to_vec)
    }
}

#[cfg(all(unix, test))]
mod tests {
    use super::*;

    #[test]
    fn locked_slots_zeroize_and_coalesce_after_last_owner() {
        let pool = Arc::new(Mutex::new(Pool::new(128, 8).unwrap()));
        let first = Pool::store(&pool, &[0xaa; 32]).unwrap();
        let middle = Arc::new(Pool::store(&pool, &[0xbb; 17]).unwrap());
        let last = Pool::store(&pool, &[0xcc; 64]).unwrap();
        assert!(Pool::store(&pool, &[0]).is_none());
        let copy = middle.clone();
        drop((middle, first, last));
        assert_eq!(pool.lock().unwrap().used, 32);
        drop(copy);
        assert_eq!(pool.lock().unwrap().used, 0);
        assert!(pool.lock().unwrap().data.iter().all(|v| *v == 0));
        let all = Pool::store(&pool, &[1; 128]).unwrap();
        assert_eq!(all.start, 0);
    }
}
