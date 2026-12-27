//! Minimal ABI for Dart's thread-safe NativeApi.postCObject entry point.
//! Layouts follow dart_native_api.h; immutable payload ownership passes to the VM.

use crate::SharedBuffer::{shared_port_release, SharedBuffer};
use bytes::Bytes;
use std::collections::VecDeque;
#[cfg(test)]
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[repr(C)]
#[derive(Clone, Copy)]
struct ObjectArray {
    length: isize,
    values: *mut *mut DartObject,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ExternalTypedData {
    kind: i32,
    length: isize,
    data: *mut u8,
    peer: *mut c_void,
    callback: unsafe extern "C" fn(*mut c_void, *mut c_void),
}

#[repr(C)]
union ObjectValue {
    external_typed_data: ExternalTypedData,
    integer: i64,
    double: f64,
    array: ObjectArray,
}

#[repr(C)]
pub struct DartObject {
    kind: i32,
    value: ObjectValue,
}

pub type PostCObject = unsafe extern "C" fn(i64, *mut DartObject) -> bool;

#[derive(Clone, Copy)]
pub struct DartPort {
    post: PostCObject,
    id: i64,
}

impl DartPort {
    /// Binds a VM-provided post function to a Dart SendPort's native identifier.
    pub fn new(post: PostCObject, id: i64) -> Self {
        Self { post, id }
    }

    /// Sends one frame through the uniform ABI-v3 batch envelope.
    pub fn send(self, bytes: Vec<u8>, buffers: Vec<Bytes>) -> bool {
        self.sendBatch(vec![(bytes, buffers)])
    }

    /// Transfers ordered frame envelopes together without copying their binary allocations.
    #[allow(non_snake_case)]
    pub fn sendBatch(self, frames: Vec<(Vec<u8>, Vec<Bytes>)>) -> bool {
        // Save only protocol headers before moving payloads into VM-owned buffers.
        let headers: Vec<_> = frames
            .iter()
            .take(128)
            .map(|(bytes, _)| {
                (
                    bytes.first().copied(),
                    bytes.get(1..9).map(|id| {
                        i64::from_le_bytes(id.try_into().expect("nine-byte frame header"))
                    }),
                )
            })
            .collect();
        // The VM's ApiMessageSerializer keys its WeakTable with ObjectPtr. With compressed
        // pointers, aligned native addresses compare by their low 32 bits. Keep EVERY
        // descriptor, including the root, in one allocation smaller than 4 GiB so distinct
        // C objects cannot alias when the VM assigns references. Payloads stay zero-copy.
        let frame_count = frames.len();
        let object_count = frames
            .iter()
            .try_fold(1 + frame_count, |count, (_, buffers)| {
                count
                    .checked_add(1)?
                    .checked_add(buffers.len().checked_mul(4)?)
            })
            .expect("Dart descriptor count must fit in address space");
        assert!(
            object_count <= u32::MAX as usize / std::mem::size_of::<DartObject>(),
            "Dart descriptor graph must fit within a 32-bit address span"
        );
        let mut staged = Vec::with_capacity(object_count);
        staged.resize_with(1 + frame_count, || integer_object(0));
        let mut peers = Vec::new();
        let mut ranges = Vec::with_capacity(frame_count);
        for (bytes, buffers) in frames {
            let start = staged.len();
            frame_objects(bytes, buffers, &mut peers, &mut staged);
            ranges.push(start..staged.len());
        }
        // Place descriptors in low-32-collision-free storage before writing any
        // self-referential array pointers; WeakTable keys tag-0 pointers by low 32 bits.
        let storage = descriptor_forbidden_low32_ranges(self.post)
            .and_then(|forbidden| allocate_descriptor_storage(object_count, &forbidden));
        let Some(mut storage) = storage else {
            // Fail closed: never post descriptors whose low 32 bits were not verified.
            // Release external peers just like a failed Dart_PostCObject would.
            let base = staged.as_mut_ptr();
            let mut pointers: Vec<Vec<*mut DartObject>> = ranges
                .iter()
                .map(|range| range.clone().map(|i| unsafe { base.add(i) }).collect())
                .collect();
            for (index, ptrs) in pointers.iter_mut().enumerate() {
                let arr = array_object(ptrs);
                staged[index + 1] = arr;
            }
            let mut batch: Vec<*mut DartObject> = (1..1 + frame_count)
                .map(|index| unsafe { base.add(index) })
                .collect();
            let root_desc = array_object(&mut batch);
            staged[0] = root_desc;
            let mut diagnostic = PostDiagnostic::capture(
                self.id,
                &staged[0],
                &staged[1..1 + frame_count],
                &ranges.iter().map(|r| &staged[r.clone()]).collect::<Vec<_>>(),
                &pointers,
                &headers,
            );
            diagnostic.accepted = Some(false);
            {
                let mut history = post_history()
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if history.len() == 32 {
                    history.pop_front();
                }
                history.push_back(diagnostic);
            }
            for peer in peers {
                unsafe { shared_port_release(std::ptr::null_mut(), peer) };
            }
            return false;
        };
        unsafe {
            std::ptr::copy_nonoverlapping(
                staged.as_ptr(),
                storage.as_mut_slice().as_mut_ptr(),
                object_count,
            );
        }
        let objects: &mut [DartObject] = storage.as_mut_slice();
        let base = objects.as_mut_ptr();
        let mut pointers: Vec<Vec<*mut DartObject>> = ranges
            .iter()
            .map(|range| {
                range
                    .clone()
                    .map(|index| unsafe { base.add(index) })
                    .collect()
            })
            .collect();
        for (index, frame) in pointers.iter_mut().enumerate() {
            unsafe { base.add(1 + index).write(array_object(frame)) };
        }
        let mut batch: Vec<*mut DartObject> = (1..1 + frame_count)
            .map(|index| unsafe { base.add(index) })
            .collect();
        unsafe { base.write(array_object(&mut batch)) };
        let frames: Vec<_> = ranges.iter().map(|range| &objects[range.clone()]).collect();
        let diagnostic = PostDiagnostic::capture(
            self.id,
            &objects[0],
            &objects[1..1 + frame_count],
            &frames,
            &pointers,
            &headers,
        );
        let sequence = diagnostic.sequence;
        {
            let mut history = post_history()
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if history.len() == 32 {
                history.pop_front();
            }
            history.push_back(diagnostic);
        }
        let accepted = unsafe { (self.post)(self.id, base) };
        // The VM may already have finalized peers. Never inspect their data after posting.
        if let Some(diagnostic) = post_history()
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .iter_mut()
            .find(|entry| entry.sequence == sequence)
        {
            diagnostic.accepted = Some(accepted);
        }
        if !accepted {
            for peer in peers {
                unsafe { shared_port_release(std::ptr::null_mut(), peer) };
            }
        }
        accepted
    }
}

/// Builds one frame's metadata and independently scoped shared-buffer receipts.
fn frame_objects(
    bytes: Vec<u8>,
    buffers: Vec<Bytes>,
    peers: &mut Vec<*mut c_void>,
    objects: &mut Vec<DartObject>,
) {
    objects.push(external_object(bytes.into(), peers));
    for bytes in buffers {
        let payload = SharedBuffer::sealed(bytes);
        let address = payload.bytes().as_ptr() as i64;
        let length = payload.bytes().len() as i64;
        let data = payload.receipt().cast_mut();
        let peer = Box::into_raw(payload).cast::<c_void>();
        peers.push(peer);
        objects.push(integer_object(peer as i64));
        objects.push(DartObject {
            kind: 13,
            value: ObjectValue {
                external_typed_data: ExternalTypedData {
                    kind: 2,
                    length: 1,
                    data,
                    peer,
                    callback: shared_port_release,
                },
            },
        });
        objects.push(integer_object(address));
        objects.push(integer_object(length));
    }
}

/// Encodes a borrowed array whose backing pointers remain alive through the VM post call.
fn array_object(values: &mut Vec<*mut DartObject>) -> DartObject {
    DartObject {
        kind: 6,
        value: ObjectValue {
            array: ObjectArray {
                length: values.len() as isize,
                values: values.as_mut_ptr(),
            },
        },
    }
}

/// Encodes one native address or length without touching binary content.
fn integer_object(integer: i64) -> DartObject {
    DartObject {
        kind: 3,
        value: ObjectValue { integer },
    }
}

/// Creates a VM-owned view while retaining only a small native ownership handle.
fn external_object(bytes: Bytes, peers: &mut Vec<*mut c_void>) -> DartObject {
    let payload = SharedBuffer::sealed(bytes);
    let data = payload.bytes().as_ptr().cast_mut();
    let length = payload.bytes().len() as isize;
    let peer = Box::into_raw(payload).cast::<c_void>();
    peers.push(peer);
    DartObject {
        kind: 13,
        value: ObjectValue {
            external_typed_data: ExternalTypedData {
                kind: 2,
                length,
                data,
                peer,
                callback: shared_port_release,
            },
        },
    }
}

// The flight recorder owns scalar snapshots only, never pointers or payload allocations.
// It is process-wide and bounded to 32 batches, 128 frames and one receipt per frame.
static POST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
thread_local! {
    static TEST_FORBIDDEN_LOW32_RANGES: RefCell<Option<Vec<(u32, u32)>>> = const { RefCell::new(None) };
}

/// Low-32 address ranges where VM-preloaded C base objects live (RW ELF segments of the postCObject module).
/// Returns `None` when discovery fails on a 64-bit Unix target so callers fail closed
/// instead of silently disabling collision avoidance. Non-Unix/32-bit targets have no compressed OOPs.
fn descriptor_forbidden_low32_ranges(post: PostCObject) -> Option<Vec<(u32, u32)>> {
    #[cfg(test)]
    if let Some(ranges) = TEST_FORBIDDEN_LOW32_RANGES.with(|cell| cell.borrow().clone()) {
        return Some(ranges);
    }
    vm_writable_low32_ranges(post)
}

#[cfg(all(unix, target_pointer_width = "64"))]
mod phdr_ffi {
    use std::ffi::{c_char, c_int, c_void};

    pub const PT_LOAD: u32 = 1;
    pub const PF_W: u32 = 2;

    #[repr(C)]
    pub struct Elf64Phdr {
        pub p_type: u32,
        pub p_flags: u32,
        pub p_offset: u64,
        pub p_vaddr: u64,
        pub p_paddr: u64,
        pub p_filesz: u64,
        pub p_memsz: u64,
        pub p_align: u64,
    }

    #[repr(C)]
    pub struct DlPhdrInfo {
        pub dlpi_addr: usize,
        pub dlpi_name: *const c_char,
        pub dlpi_phdr: *const Elf64Phdr,
        pub dlpi_phnum: u16,
    }

    #[repr(C)]
    pub struct DlInfo {
        pub dli_fname: *const c_char,
        pub dli_fbase: *mut c_void,
        pub dli_sname: *const c_char,
        pub dli_saddr: *mut c_void,
    }

    unsafe extern "C" {
        pub fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
        pub fn dl_iterate_phdr(
            callback: unsafe extern "C" fn(*mut DlPhdrInfo, usize, *mut c_void) -> c_int,
            data: *mut c_void,
        ) -> c_int;
        pub fn mmap(
            addr: *mut c_void,
            length: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: i64,
        ) -> *mut c_void;
        pub fn munmap(addr: *mut c_void, length: usize) -> c_int;
    }

    pub const PROT_READ: c_int = 1;
    pub const PROT_WRITE: c_int = 2;
    pub const MAP_PRIVATE: c_int = 0x02;
    pub const MAP_ANON: c_int = 0x20;
    pub const MAP_FIXED_NOREPLACE: c_int = 0x100000;
}

/// RAII descriptor storage backed by an anonymous mmap so its exact virtual
/// address (and low 32 bits) is chosen explicitly and freed with munmap.
struct DescriptorStorage {
    #[cfg(all(unix, target_pointer_width = "64"))]
    mapping: *mut c_void,
    #[cfg(all(unix, target_pointer_width = "64"))]
    mapping_len: usize,
    #[cfg(all(unix, target_pointer_width = "64"))]
    byte_offset: usize,
    #[cfg(not(all(unix, target_pointer_width = "64")))]
    vec: Vec<DartObject>,
    object_count: usize,
}

impl DescriptorStorage {
    fn as_mut_slice(&mut self) -> &mut [DartObject] {
        #[cfg(all(unix, target_pointer_width = "64"))]
        unsafe {
            return std::slice::from_raw_parts_mut(
                (self.mapping as *mut u8).add(self.byte_offset) as *mut DartObject,
                self.object_count,
            );
        }
        #[cfg(not(all(unix, target_pointer_width = "64")))]
        {
            &mut self.vec[..self.object_count]
        }
    }
}

impl Drop for DescriptorStorage {
    fn drop(&mut self) {
        #[cfg(all(unix, target_pointer_width = "64"))]
        unsafe {
            phdr_ffi::munmap(self.mapping, self.mapping_len);
        }
    }
}

#[cfg(all(unix, target_pointer_width = "64"))]
fn vm_writable_low32_ranges(post: PostCObject) -> Option<Vec<(u32, u32)>> {
    use phdr_ffi::{dl_iterate_phdr, dladdr, DlInfo, DlPhdrInfo, PF_W, PT_LOAD};
    use std::ffi::c_int;
    struct Query {
        module_base: usize,
        found_module: bool,
        ranges: Vec<(u32, u32)>,
    }
    unsafe extern "C" fn visit(info: *mut DlPhdrInfo, _size: usize, data: *mut c_void) -> c_int {
        let query = unsafe { &mut *(data as *mut Query) };
        let info = unsafe { &*info };
        if info.dlpi_addr != query.module_base {
            return 0;
        }
        query.found_module = true;
        for index in 0..usize::from(info.dlpi_phnum) {
            let phdr = unsafe { &*info.dlpi_phdr.add(index) };
            if phdr.p_type == PT_LOAD && (phdr.p_flags & PF_W) != 0 && phdr.p_memsz > 0 {
                let start = info.dlpi_addr.wrapping_add(phdr.p_vaddr as usize).wrapping_sub(64);
                let end = info
                    .dlpi_addr
                    .wrapping_add(phdr.p_vaddr as usize)
                    .wrapping_add(phdr.p_memsz as usize)
                    .wrapping_add(64);
                query.ranges.push((start as u32, end as u32));
            }
        }
        1
    }
    let mut info = std::mem::MaybeUninit::<DlInfo>::zeroed();
    let addr = post as *const c_void;
    if unsafe { dladdr(addr, info.as_mut_ptr()) } == 0 {
        return None;
    }
    let mut query = Query {
        module_base: unsafe { info.assume_init() }.dli_fbase as usize,
        found_module: false,
        ranges: Vec::new(),
    };
    unsafe {
        dl_iterate_phdr(visit, (&mut query as *mut Query).cast::<c_void>());
    }
    if !query.found_module {
        return None;
    }
    Some(query.ranges)
}

#[cfg(not(all(unix, target_pointer_width = "64")))]
fn vm_writable_low32_ranges(_post: PostCObject) -> Option<Vec<(u32, u32)>> {
    Some(Vec::new())
}

fn low32_in_ranges(value: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|&(lo, hi)| {
        if lo <= hi {
            value >= lo && value < hi
        } else {
            value >= lo || value < hi
        }
    })
}

/// Allocates descriptor storage whose low 32-bit addresses never collide with
/// the VM's pre-registered static cobj_* base objects (sentinel, null, types, etc.).
/// WeakTable compares tag-0 pointers by their low 32 bits, so colliding with a static
/// base object makes the VM substitute that base ref (e.g. Object::sentinel()) into
/// the deserialized message array.
///
/// Uses `mmap(MAP_FIXED_NOREPLACE)` at explicitly chosen candidate low-32 addresses
/// (large strides across 4 GiB, never small linear offsets) and verifies every
/// descriptor's low 32 bits before returning. Returns `None` if no clean placement
/// is found; callers must fail closed rather than posting unverified addresses.
#[cfg(all(unix, target_pointer_width = "64"))]
fn allocate_descriptor_storage(
    object_count: usize,
    forbidden: &[(u32, u32)],
) -> Option<DescriptorStorage> {
    use phdr_ffi::{
        mmap, munmap, MAP_ANON, MAP_FIXED_NOREPLACE, MAP_PRIVATE, PROT_READ, PROT_WRITE,
    };
    if forbidden.is_empty() {
        return None;
    }
    let object_bytes = object_count * std::mem::size_of::<DartObject>();
    let page = 4096usize;
    let mapping_len = (object_bytes + 2 * page + page - 1) & !(page - 1);
    if mapping_len == 0 {
        return None;
    }
    // Candidate low-32 page bases across 4 GiB (skip 0..16 MiB reserved/null page neighborhoods).
    // Stride by 2 MiB so candidates jump across large forbidden windows; 2048 candidates cover 4 GiB.
    for candidate in 1..2048u32 {
        // Mix low 32-bit page addresses deterministically with large prime strides.
        let low_page = (0x2000_0000u32.wrapping_add(candidate.wrapping_mul(0x7f4a_7c15))) & !0xfff;
        // Place object array on the second page (byte_offset = 4096) so the whole array
        // fits inside mapping_len without unmapped pages before/after.
        let target_base = (low_page as usize).wrapping_sub(page);
        if target_base < 0x1_0000 {
            continue;
        }
        // Pre-check all descriptor low-32 addresses in this page block before syscall.
        let mut clean = true;
        for index in 0..object_count {
            let low = (low_page as usize + index * std::mem::size_of::<DartObject>()) as u32;
            if low32_in_ranges(low, forbidden) {
                clean = false;
                break;
            }
        }
        if !clean {
            continue;
        }
        let mapped = unsafe {
            mmap(
                target_base as *mut c_void,
                mapping_len,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANON | MAP_FIXED_NOREPLACE,
                -1,
                0,
            )
        };
        if mapped as isize == -1 {
            continue;
        }
        let actual_low_page = (mapped as usize + page) as u32;
        // Verify mapped virtual address truly landed on the requested low-32 page.
        if (actual_low_page & !0xfff) != (low_page & !0xfff) {
            unsafe { munmap(mapped, mapping_len) };
            continue;
        }
        let mut verified = true;
        for index in 0..object_count {
            let low = (actual_low_page as usize + index * std::mem::size_of::<DartObject>()) as u32;
            if low32_in_ranges(low, forbidden) {
                verified = false;
                break;
            }
        }
        if !verified {
            unsafe { munmap(mapped, mapping_len) };
            continue;
        }
        return Some(DescriptorStorage {
            mapping: mapped,
            mapping_len,
            byte_offset: page,
            object_count,
        });
    }
    None
}

#[cfg(not(all(unix, target_pointer_width = "64")))]
fn allocate_descriptor_storage(
    object_count: usize,
    _forbidden: &[(u32, u32)],
) -> Option<DescriptorStorage> {
    // Non-64-bit Unix targets do not use compressed OOP low-32 WeakTable keys.
    let mut vec = Vec::with_capacity(object_count);
    vec.resize_with(object_count, || integer_object(0));
    Some(DescriptorStorage {
        vec,
        object_count,
    })
}

/// Returns the bounded process-wide post recorder without retaining business payloads.
fn post_history() -> &'static Mutex<VecDeque<PostDiagnostic>> {
    static HISTORY: OnceLock<Mutex<VecDeque<PostDiagnostic>>> = OnceLock::new();
    HISTORY.get_or_init(|| Mutex::new(VecDeque::with_capacity(32)))
}

#[derive(Clone)]
struct ObjectDiagnostic {
    address: usize,
    kind: i32,
    typed_kind: Option<i32>,
    length: Option<isize>,
    data: Option<usize>,
    peer: Option<usize>,
}

impl ObjectDiagnostic {
    /// Copies initialized descriptor fields before the VM can assume payload ownership.
    fn capture(object: &DartObject) -> Self {
        let mut result = Self {
            address: object as *const _ as usize,
            kind: object.kind,
            typed_kind: None,
            length: None,
            data: None,
            peer: None,
        };
        if object.kind == 13 {
            // Read the initialized descriptor union, never the external allocation itself.
            let external = unsafe { object.value.external_typed_data };
            result.typed_kind = Some(external.kind);
            result.length = Some(external.length);
            result.data = Some(external.data as usize);
            result.peer = Some(external.peer as usize);
        }
        result
    }

    /// Formats the captured descriptor without dereferencing native addresses.
    fn describe(&self) -> String {
        format!(
            "object=0x{:x} type={} typedType={:?} length={:?} data={:x?} peer={:x?}",
            self.address, self.kind, self.typed_kind, self.length, self.data, self.peer
        )
    }
}

#[derive(Clone)]
struct FrameDiagnostic {
    envelope: usize,
    values: usize,
    slots: usize,
    header: (Option<u8>, Option<i64>),
    metadata: Option<ObjectDiagnostic>,
    first_receipt: Option<ObjectDiagnostic>,
    first_bad_slot: Option<usize>,
    pointer_mismatches: usize,
}

#[derive(Clone)]
struct PostDiagnostic {
    sequence: u64,
    port: i64,
    unix_millis: u128,
    root: usize,
    values: usize,
    frame_count: usize,
    frames: Vec<FrameDiagnostic>,
    accepted: Option<bool>,
}

impl PostDiagnostic {
    /// Records the outgoing graph while all descriptor and pointer arrays are live.
    fn capture(
        port: i64,
        root: &DartObject,
        envelopes: &[DartObject],
        frames: &[&[DartObject]],
        pointers: &[Vec<*mut DartObject>],
        headers: &[(Option<u8>, Option<i64>)],
    ) -> Self {
        // These arrays were constructed immediately above and have not been passed to the VM.
        let root_array = unsafe { root.value.array };
        let snapshots = frames
            .iter()
            .zip(envelopes)
            .zip(pointers)
            .zip(headers)
            .map(|(((frame, envelope), values), header)| {
                let array = unsafe { envelope.value.array };
                FrameDiagnostic {
                    envelope: envelope as *const _ as usize,
                    values: array.values as usize,
                    slots: frame.len(),
                    header: *header,
                    metadata: frame.first().map(ObjectDiagnostic::capture),
                    first_receipt: frame.get(2).map(ObjectDiagnostic::capture),
                    first_bad_slot: frame.iter().enumerate().position(|(slot, object)| {
                        let expected = if slot == 0 || slot % 4 == 2 { 13 } else { 3 };
                        object.kind != expected
                            || (expected == 13
                                && unsafe { object.value.external_typed_data.kind != 2 })
                    }),
                    pointer_mismatches: frame
                        .iter()
                        .zip(values)
                        .filter(|(object, pointer)| {
                            **pointer as usize != *object as *const DartObject as usize
                        })
                        .count(),
                }
            })
            .collect();
        Self {
            sequence: POST_SEQUENCE.fetch_add(1, Ordering::Relaxed),
            port,
            unix_millis: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            root: root as *const _ as usize,
            values: root_array.values as usize,
            frame_count: frames.len(),
            frames: snapshots,
            accepted: None,
        }
    }
}

/// Copies the bounded flight recorder before the error logger can trigger more deliveries.
/// Formatting and logging happen outside its lock and never dereference captured addresses.
pub fn recent_post_diagnostics(port: Option<i64>) -> Vec<String> {
    let history: Vec<_> = post_history()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter(|entry| port.is_none_or(|port| entry.port == port))
        .cloned()
        .collect();
    let mut lines = vec![format!(
        "ffi_tx_history diagnostics=ffi-v1 port={port:?} retained={} capacity=32 frameLimit=128 arch={} pointerBytes={} objectBytes={} arrayType=6 externalType=13 uint8Type=2",
        history.len(), std::env::consts::ARCH, std::mem::size_of::<usize>(), std::mem::size_of::<DartObject>()
    )];
    for entry in history {
        lines.push(format!(
            "ffi_tx_batch post={} nativePort={} unixMs={} accepted={:?} root=0x{:x} values=0x{:x} frames={} captured={}",
            entry.sequence, entry.port, entry.unix_millis, entry.accepted, entry.root, entry.values,
            entry.frame_count, entry.frames.len()
        ));
        for (index, frame) in entry.frames.iter().enumerate() {
            lines.push(format!(
                "ffi_tx_frame post={} index={index} envelope=0x{:x} values=0x{:x} slots={} kind={:?} id={:?} firstBadSlot={:?} pointerMismatches={} metadata=[{}] receipt=[{}]",
                entry.sequence, frame.envelope, frame.values, frame.slots, frame.header.0, frame.header.1,
                frame.first_bad_slot, frame.pointer_mismatches,
                frame.metadata.as_ref().map(ObjectDiagnostic::describe).unwrap_or_default(),
                frame.first_receipt.as_ref().map(ObjectDiagnostic::describe).unwrap_or_default(),
            ));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashSet;

    thread_local! {
        static GRAPH_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// Validates VM reference identities and frame contents without taking buffer ownership.
    unsafe fn validate_graph(root: *mut DartObject) -> Result<(), String> {
        let mut pending = vec![root];
        let mut addresses = HashSet::new();
        let mut identities = HashSet::new();
        while let Some(pointer) = pending.pop() {
            let address = pointer as usize;
            if !addresses.insert(address) || !identities.insert(address as u32) {
                return Err("Distinct descriptors share a VM reference identity".into());
            }
            match (*pointer).kind {
                6 => {
                    let array = (*pointer).value.array;
                    pending.extend_from_slice(std::slice::from_raw_parts(
                        array.values,
                        array.length as usize,
                    ));
                }
                3 => {}
                13 if (*pointer).value.external_typed_data.kind == 2 => {}
                kind => return Err(format!("Unexpected descriptor type: {kind}")),
            }
        }
        let min = *addresses.iter().min().unwrap();
        let max = *addresses.iter().max().unwrap();
        if max - min > u32::MAX as usize {
            return Err("Descriptor graph has no bounded 32-bit address span".into());
        }
        let batch = (*root).value.array;
        for index in 0..batch.length as usize {
            let frame = (**batch.values.add(index)).value.array;
            if frame.length as usize != 1 + 4 * (index % 3) {
                return Err(format!("Invalid frame slot count at {index}"));
            }
            let metadata = (**frame.values).value.external_typed_data;
            let bytes = std::slice::from_raw_parts(metadata.data, metadata.length as usize);
            if bytes.len() != 309 || bytes[0] != 1 || bytes[1..9] != (index as i64).to_le_bytes() {
                return Err(format!("Invalid metadata at {index}"));
            }
        }
        Ok(())
    }

    /// Rejects the validated post so the sender must release every external buffer itself.
    unsafe extern "C" fn inspect_post(_: i64, root: *mut DartObject) -> bool {
        GRAPH_ERROR.with(|error| *error.borrow_mut() = validate_graph(root).err());
        false
    }

    /// Checks complete graphs at production batch sizes, including roots and buffer receipts.
    #[test]
    fn batch_descriptors_preserve_compressed_reference_identity() {
        for count in [1, 12, 128] {
            let frames = (0..count)
                .map(|index| {
                    let mut metadata = vec![0; 309];
                    metadata[0] = 1;
                    metadata[1..9].copy_from_slice(&(index as i64).to_le_bytes());
                    let buffers = (0..index % 3)
                        .map(|size| Bytes::from(vec![index as u8; size]))
                        .collect();
                    (metadata, buffers)
                })
                .collect();
            assert!(!DartPort::new(inspect_post, 1).sendBatch(frames));
            GRAPH_ERROR.with(|error| assert_eq!(*error.borrow(), None));
        }
    }

    thread_local! {
        static COLLISION_RANGES: RefCell<Vec<(u32, u32)>> = const { RefCell::new(Vec::new()) };
        static ALIAS_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// Mimics VM ApiMessageSerializer's WeakTable: keys are low 32 bits for tag-0 pointers.
    unsafe fn inspect_low32_against_forbidden(root: *mut DartObject) -> bool {
        let ranges = COLLISION_RANGES.with(|cell| cell.borrow().clone());
        let mut stack = vec![root];
        let mut visited = HashSet::new();
        while let Some(pointer) = stack.pop() {
            if !visited.insert(pointer as usize) {
                continue;
            }
            let low = pointer as usize as u32;
            for &(lo, hi) in &ranges {
                let in_range = if lo <= hi {
                    low >= lo && low < hi
                } else {
                    low >= lo || low < hi
                };
                if in_range {
                    ALIAS_ERROR.with(|cell| {
                        *cell.borrow_mut() = Some(format!(
                            "descriptor {pointer:p} low32=0x{low:08x} aliases VM static base-object range"
                        ));
                    });
                    return false;
                }
            }
            if (*pointer).kind == 6 {
                let array = (*pointer).value.array;
                for i in 0..array.length as usize {
                    stack.push(*array.values.add(i));
                }
            }
        }
        true
    }

    unsafe extern "C" fn reject_aliased_post(_: i64, root: *mut DartObject) -> bool {
        inspect_low32_against_forbidden(root)
    }

    /// Reproduces the VM base-object WeakTable collision: descriptors whose low 32 bits
    /// match a pre-registered static cobj_* address must not be aliased to that base ref.
    #[test]
    fn send_batch_avoids_vm_static_base_object_low32_ranges() {
        // Warm up the exact allocation size so glibc reuses this address on the next Vec.
        let probe_count = 1 + 64 + 64 * 17;
        let mut warm = Vec::<DartObject>::with_capacity(probe_count);
        warm.resize_with(probe_count, || integer_object(0));
        let warm_addr = warm.as_mut_ptr() as usize as u32;
        drop(warm);

        // Protect a 256 KiB low-32 window around the expected allocation.
        let span = (probe_count * std::mem::size_of::<DartObject>()) as u32;
        let lo = warm_addr.wrapping_sub(65536);
        let hi = lo.wrapping_add(span).wrapping_add(196608);
        COLLISION_RANGES.with(|cell| cell.borrow_mut().push((lo, hi)));
        TEST_FORBIDDEN_LOW32_RANGES.with(|cell| cell.borrow_mut().replace(vec![(lo, hi)]));

        let frames = (0..64)
            .map(|index| {
                let mut metadata = vec![0; 309];
                metadata[0] = 1;
                metadata[1..9].copy_from_slice(&(index as i64).to_le_bytes());
                let buffers = (0..index % 4)
                    .map(|b| Bytes::from(vec![b as u8; 32]))
                    .collect();
                (metadata, buffers)
            })
            .collect();
        DartPort::new(reject_aliased_post, 1).sendBatch(frames);
        ALIAS_ERROR.with(|cell| assert_eq!(*cell.borrow(), None, "WeakTable low-32 collision occurred"));
    }

    // Non-const static in .data (PF_W), matching C++ `static Dart_CObject cobj_sentinel`.
    static mut FAKE_VM_STATIC_BASE: u64 = 0x8081;

    /// Verifies ELF discovery finds the module's PF_W segments and contains non-const statics.
    #[test]
    fn vm_writable_ranges_cover_module_static_data() {
        unsafe extern "C" fn dummy_post(_: i64, _: *mut DartObject) -> bool { true }
        let ranges = vm_writable_low32_ranges(dummy_post).expect("dladdr must succeed for test fn");
        assert!(!ranges.is_empty(), "ELF PT_LOAD PF_W ranges must be discovered");
        let static_low = unsafe { std::ptr::addr_of!(FAKE_VM_STATIC_BASE) as usize } as u32;
        let mut info = std::mem::MaybeUninit::<phdr_ffi::DlInfo>::zeroed();
        assert_eq!(
            unsafe { phdr_ffi::dladdr(dummy_post as *const std::ffi::c_void, info.as_mut_ptr()) },
            1,
        );
        // dummy_post and FAKE_VM_STATIC_BASE are in the same test binary.
        assert!(low32_in_ranges(static_low, &ranges));
    }

    /// A wide forbidden window defeats small-offset probing: allocator must never
    /// return an unverified block whose descriptors fall inside forbidden ranges.
    #[test]
    fn allocate_storage_never_returns_unverified_fallback_for_wide_window() {
        let object_count = 64usize;
        let mut probe = Vec::with_capacity(object_count);
        probe.resize_with(object_count, || integer_object(0));
        let probe_low = probe.as_ptr() as usize as u32;
        drop(probe);
        // 512 MiB window centered on current allocation address: small-offset probing cannot leave it.
        let lo = probe_low.wrapping_sub(256 * 1024 * 1024) & !0xffff;
        let forbidden = vec![(lo, lo.wrapping_add(512 * 1024 * 1024))];
        if let Some(mut storage) = allocate_descriptor_storage(object_count, &forbidden) {
            let base = storage.as_mut_slice().as_mut_ptr() as usize;
            for index in 0..object_count {
                let low = (base + index * std::mem::size_of::<DartObject>()) as u32;
                assert!(
                    !low32_in_ranges(low, &forbidden),
                    "returned descriptor {} low32=0x{:08x} lies inside forbidden range (unverified fallback)",
                    index,
                    low
                );
            }
        }
        // Note: allocator is permitted to return None when it cannot find a clean slot,
        // as long as it NEVER returns an unverified slot (checked above).
    }

    /// When every 4 GiB low-32 address is forbidden, allocation must return None and sendBatch
    /// must fail closed (return false, not call post, and release peers) without panicking.
    #[test]
    fn send_batch_fails_closed_when_no_clean_low32_address_exists() {
        // Union of normal and wrap-around intervals covers every u32 low-32 address.
        let full = vec![(0u32, 0x8000_0000u32), (0x7fff_0000u32, 0x1000u32)];
        TEST_FORBIDDEN_LOW32_RANGES.with(|cell| cell.borrow_mut().replace(full));
        // post callback that records whether it was invoked (must stay 0).
        unsafe extern "C" fn counting_post(_: i64, _: *mut DartObject) -> bool {
            POST_CALLED_IN_TEST.with(|c| *c.borrow_mut() += 1);
            true
        }
        POST_CALLED_IN_TEST.with(|c| *c.borrow_mut() = 0);
        let frames = vec![(vec![0u8; 16], Vec::new())];
        let ok = DartPort::new(counting_post, 1).sendBatch(frames);
        assert!(!ok, "sendBatch must fail closed when forbidden covers all low32 addresses");
        assert_eq!(POST_CALLED_IN_TEST.with(|c| *c.borrow()), 0, "post must not be called with unverified addresses");
        TEST_FORBIDDEN_LOW32_RANGES.with(|cell| *cell.borrow_mut() = None);
    }

    thread_local! {
        static POST_CALLED_IN_TEST: std::cell::RefCell<usize> = const { std::cell::RefCell::new(0) };
    }
}