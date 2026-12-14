use std::{
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
};

pub(super) type Counter = Arc<AtomicUsize>;

pub(super) fn allocator(counter: &Counter) -> v8::UniqueRef<v8::Allocator> {
    static VTABLE: v8::RustAllocatorVtable<AtomicUsize> = v8::RustAllocatorVtable {
        allocate,
        allocate_uninitialized,
        free,
        drop: drop_counter,
        max_allocation_size: None,
    };
    // SAFETY: V8 owns this Arc reference until it calls drop_counter.
    unsafe { v8::new_rust_allocator(Arc::into_raw(counter.clone()), &VTABLE) }
}

unsafe extern "C" fn allocate(counter: &AtomicUsize, len: usize) -> *mut c_void {
    let data = unsafe { libc::calloc(1, len) };
    if !data.is_null() {
        counter.fetch_add(len, Relaxed);
    }
    data
}

unsafe extern "C" fn allocate_uninitialized(counter: &AtomicUsize, len: usize) -> *mut c_void {
    let data = unsafe { libc::malloc(len) };
    if !data.is_null() {
        counter.fetch_add(len, Relaxed);
    }
    data
}

unsafe extern "C" fn free(counter: &AtomicUsize, data: *mut c_void, len: usize) {
    if !data.is_null() {
        counter.fetch_sub(len, Relaxed);
        unsafe { libc::free(data) };
    }
}

unsafe extern "C" fn drop_counter(counter: *const AtomicUsize) {
    drop(unsafe { Arc::from_raw(counter) });
}

pub(super) fn backing_store(
    mut bytes: Vec<u8>,
    counter: &Counter,
) -> v8::UniqueRef<v8::BackingStore> {
    if bytes.is_empty() {
        return v8::ArrayBuffer::new_backing_store_from_vec(bytes);
    }
    unsafe extern "C" fn drop_vec(_: *mut c_void, len: usize, state: *mut c_void) {
        let (bytes, counter) = *unsafe { Box::from_raw(state.cast::<(Vec<u8>, Counter)>()) };
        counter.fetch_sub(len, Relaxed);
        drop(bytes);
    }
    let len = bytes.len();
    let data = bytes.as_mut_ptr().cast();
    counter.fetch_add(len, Relaxed);
    let state = Box::into_raw(Box::new((bytes, counter.clone()))).cast();
    // SAFETY: the vector and counter remain owned by state until V8 calls drop_vec.
    unsafe { v8::ArrayBuffer::new_backing_store_from_ptr(data, len, drop_vec, state) }
}
