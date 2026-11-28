//! AMX Mod X `cellarray.inc` (`Array*`) and `celltrie.inc` (`Trie*`) handle-backed dynamic
//! containers.
//!
//! Clean-room GPL-3.0-or-later implementation referencing AMX Mod X `cellarray.inc`, `celltrie.inc`,
//! `datastructs.cpp` (read 2026-11-28).

use std::collections::BTreeMap;

use crate::vm::{AmxError, PawnVm};

/// Dynamic array of fixed-cellsize rows (AMXX `Array:*`).
#[derive(Debug, Clone)]
pub(crate) struct CellArray {
    pub cellsize: usize,
    pub items: Vec<Vec<i32>>,
}

impl CellArray {
    fn new(cellsize: usize, reserved: usize) -> Self {
        Self {
            cellsize: cellsize.max(1),
            items: Vec::with_capacity(reserved.min(4096)),
        }
    }

    fn encode_string(&self, s: &str) -> Vec<i32> {
        let mut row = Vec::new();
        if self.cellsize <= 1 {
            // Allow ArrayCreate() (cellsize=1) to still round-trip strings cleanly.
            row.reserve(s.len() + 1);
            for &b in s.as_bytes() {
                row.push(i32::from(b));
            }
            row.push(0);
        } else {
            row.resize(self.cellsize, 0);
            let max_chars = self.cellsize - 1;
            for (i, &b) in s.as_bytes().iter().take(max_chars).enumerate() {
                row[i] = i32::from(b);
            }
            row[s.len().min(max_chars)] = 0;
        }
        row
    }

    fn decode_string(row: &[i32]) -> String {
        let mut bytes = Vec::new();
        for &cell in row {
            if cell == 0 {
                break;
            }
            bytes.push((cell & 0xFF) as u8);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Value stored in an AMXX `Trie:*` map.
#[derive(Debug, Clone)]
pub(crate) enum TrieValue {
    Cell(i32),
    Str(String),
    Array(Vec<i32>),
}

/// Snapshot of keys from a `Trie` (`TrieSnapshotCreate`).
#[derive(Debug, Clone)]
pub(crate) struct TrieSnapshot {
    pub keys: Vec<String>,
}

/// Iterator over a `Trie` (`TrieIterCreate`).
#[derive(Debug, Clone)]
pub(crate) struct TrieIter {
    pub entries: Vec<(String, TrieValue)>,
    pub pos: usize,
}

/// Handle-backed container tables owned by [`AmxxHostState`](crate::natives::AmxxHostState).
#[derive(Debug, Default)]
pub(crate) struct ContainerStore {
    next_array_handle: i32,
    arrays: BTreeMap<i32, CellArray>,
    next_trie_handle: i32,
    tries: BTreeMap<i32, BTreeMap<String, TrieValue>>,
    next_snapshot_handle: i32,
    snapshots: BTreeMap<i32, TrieSnapshot>,
    next_iter_handle: i32,
    iters: BTreeMap<i32, TrieIter>,
}

impl ContainerStore {
    pub(crate) fn new() -> Self {
        Self {
            next_array_handle: 1,
            arrays: BTreeMap::new(),
            next_trie_handle: 1,
            tries: BTreeMap::new(),
            next_snapshot_handle: 1,
            snapshots: BTreeMap::new(),
            next_iter_handle: 1,
            iters: BTreeMap::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.arrays.clear();
        self.tries.clear();
        self.snapshots.clear();
        self.iters.clear();
    }

    fn alloc_array_handle(&mut self) -> i32 {
        if self.next_array_handle <= 0 {
            self.next_array_handle = 1;
        }
        let h = self.next_array_handle;
        self.next_array_handle = self.next_array_handle.wrapping_add(1).max(1);
        h
    }

    fn alloc_trie_handle(&mut self) -> i32 {
        if self.next_trie_handle <= 0 {
            self.next_trie_handle = 1;
        }
        let h = self.next_trie_handle;
        self.next_trie_handle = self.next_trie_handle.wrapping_add(1).max(1);
        h
    }

    fn alloc_snapshot_handle(&mut self) -> i32 {
        if self.next_snapshot_handle <= 0 {
            self.next_snapshot_handle = 1;
        }
        let h = self.next_snapshot_handle;
        self.next_snapshot_handle = self.next_snapshot_handle.wrapping_add(1).max(1);
        h
    }

    fn alloc_iter_handle(&mut self) -> i32 {
        if self.next_iter_handle <= 0 {
            self.next_iter_handle = 1;
        }
        let h = self.next_iter_handle;
        self.next_iter_handle = self.next_iter_handle.wrapping_add(1).max(1);
        h
    }

    /// Resolves a `&Handle` destroy parameter: prefers by-ref cell read & zeroes the variable,
    /// falling back to treating the raw argument as a handle if hand-assembled callers pass it
    /// by value.
    fn resolve_destroy_handle<T>(
        map: &mut BTreeMap<i32, T>,
        vm: &mut PawnVm,
        raw_param: i32,
    ) -> i32 {
        if raw_param >= 0
            && raw_param % 4 == 0
            && let Ok(cell_val) = vm.read_cell(raw_param)
            && map.remove(&cell_val).is_some()
        {
            let _ = vm.write_cell(raw_param, 0);
            return 1;
        }
        if map.remove(&raw_param).is_some() {
            return 1;
        }
        if raw_param >= 0 && raw_param % 4 == 0 {
            let _ = vm.write_cell(raw_param, 0);
        }
        0
    }

    /// Dispatches any `Array*` or `Trie*` native. Returns `None` if `name` is not a container native.
    pub(crate) fn try_call_native(
        &mut self,
        vm: &mut PawnVm,
        name: &str,
        params_addr: i32,
    ) -> Option<Result<i32, AmxError>> {
        match name {
            // --- cellarray.inc ---
            "ArrayCreate" => Some(self.array_create(vm, params_addr)),
            "ArrayClone" => Some(self.array_clone(vm, params_addr)),
            "ArrayDestroy" => Some(self.array_destroy(vm, params_addr)),
            "ArrayClear" => Some(self.array_clear(vm, params_addr)),
            "ArraySize" => Some(self.array_size(vm, params_addr)),
            "ArrayResize" => Some(self.array_resize(vm, params_addr)),
            "ArrayPushCell" => Some(self.array_push_cell(vm, params_addr)),
            "ArrayPushString" => Some(self.array_push_string(vm, params_addr)),
            "ArrayPushArray" => Some(self.array_push_array(vm, params_addr)),
            "ArrayGetCell" => Some(self.array_get_cell(vm, params_addr)),
            "ArrayGetString" => Some(self.array_get_string(vm, params_addr)),
            "ArrayGetArray" => Some(self.array_get_array(vm, params_addr)),
            "ArraySetCell" => Some(self.array_set_cell(vm, params_addr)),
            "ArraySetString" => Some(self.array_set_string(vm, params_addr)),
            "ArraySetArray" => Some(self.array_set_array(vm, params_addr)),
            "ArrayInsertCellBefore" => Some(self.array_insert_cell(vm, params_addr, false)),
            "ArrayInsertCellAfter" => Some(self.array_insert_cell(vm, params_addr, true)),
            "ArrayInsertStringBefore" => Some(self.array_insert_string(vm, params_addr, false)),
            "ArrayInsertStringAfter" => Some(self.array_insert_string(vm, params_addr, true)),
            "ArrayInsertArrayBefore" => Some(self.array_insert_array(vm, params_addr, false)),
            "ArrayInsertArrayAfter" => Some(self.array_insert_array(vm, params_addr, true)),
            "ArraySwap" => Some(self.array_swap(vm, params_addr)),
            "ArrayDeleteItem" => Some(self.array_delete_item(vm, params_addr)),
            "ArrayFindString" => Some(self.array_find_string(vm, params_addr)),
            "ArrayFindValue" => Some(self.array_find_value(vm, params_addr)),

            // --- celltrie.inc ---
            "TrieCreate" => Some(self.trie_create()),
            "TrieDestroy" => Some(self.trie_destroy(vm, params_addr)),
            "TrieClear" => Some(self.trie_clear(vm, params_addr)),
            "TrieKeyExists" => Some(self.trie_key_exists(vm, params_addr)),
            "TrieDeleteKey" => Some(self.trie_delete_key(vm, params_addr)),
            "TrieGetSize" => Some(self.trie_get_size(vm, params_addr)),
            "TrieSetCell" => Some(self.trie_set_cell(vm, params_addr)),
            "TrieSetString" => Some(self.trie_set_string(vm, params_addr)),
            "TrieSetArray" => Some(self.trie_set_array(vm, params_addr)),
            "TrieGetCell" => Some(self.trie_get_cell(vm, params_addr)),
            "TrieGetString" => Some(self.trie_get_string(vm, params_addr)),
            "TrieGetArray" => Some(self.trie_get_array(vm, params_addr)),
            "TrieSnapshotCreate" => Some(self.trie_snapshot_create(vm, params_addr)),
            "TrieSnapshotLength" => Some(self.trie_snapshot_length(vm, params_addr)),
            "TrieSnapshotKeyBufferSize" => Some(self.trie_snapshot_key_buf_size(vm, params_addr)),
            "TrieSnapshotGetKey" => Some(self.trie_snapshot_get_key(vm, params_addr)),
            "TrieSnapshotDestroy" => Some(self.trie_snapshot_destroy(vm, params_addr)),
            "TrieIterCreate" => Some(self.trie_iter_create(vm, params_addr)),
            "TrieIterEnded" => Some(self.trie_iter_ended(vm, params_addr)),
            "TrieIterNext" => Some(self.trie_iter_next(vm, params_addr)),
            "TrieIterGetKey" => Some(self.trie_iter_get_key(vm, params_addr)),
            "TrieIterGetSize" => Some(self.trie_iter_get_size(vm, params_addr)),
            "TrieIterGetCell" => Some(self.trie_iter_get_cell(vm, params_addr)),
            "TrieIterGetString" => Some(self.trie_iter_get_string(vm, params_addr)),
            "TrieIterGetArray" => Some(self.trie_iter_get_array(vm, params_addr)),
            "TrieIterDestroy" => Some(self.trie_iter_destroy(vm, params_addr)),
            _ => None,
        }
    }

    // --- cellarray implementations ---

    fn array_create(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let cellsize = if argc >= 1 {
            vm.param(params_addr, 1)?.max(1) as usize
        } else {
            1
        };
        let reserved = if argc >= 2 {
            vm.param(params_addr, 2)?.max(0) as usize
        } else {
            32
        };
        let handle = self.alloc_array_handle();
        self.arrays
            .insert(handle, CellArray::new(cellsize.min(4096), reserved));
        Ok(handle)
    }

    fn array_clone(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let Some(cloned) = self.arrays.get(&which).cloned() else {
            return Ok(0);
        };
        let handle = self.alloc_array_handle();
        self.arrays.insert(handle, cloned);
        Ok(handle)
    }

    fn array_destroy(&mut self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let raw = vm.param(params_addr, 1)?;
        Ok(Self::resolve_destroy_handle(&mut self.arrays, vm, raw))
    }

    fn array_clear(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        if let Some(arr) = self.arrays.get_mut(&which) {
            arr.items.clear();
            Ok(1)
        } else {
            Ok(0)
        }
    }

    fn array_size(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        Ok(self.arrays.get(&which).map_or(0, |a| a.items.len() as i32))
    }

    fn array_resize(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let newsize = vm.param(params_addr, 2)?;
        let Ok(sz) = usize::try_from(newsize) else {
            return Ok(0);
        };
        if let Some(arr) = self.arrays.get_mut(&which) {
            let cs = arr.cellsize;
            arr.items.resize_with(sz.min(65536), || vec![0; cs]);
            Ok(1)
        } else {
            Ok(0)
        }
    }

    fn array_push_cell(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let val = vm.param(params_addr, 2)?;
        let Some(arr) = self.arrays.get_mut(&which) else {
            return Ok(-1);
        };
        let mut row = vec![0; arr.cellsize];
        row[0] = val;
        arr.items.push(row);
        Ok((arr.items.len() - 1) as i32)
    }

    fn array_push_string(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let text = vm.param_string(params_addr, 2)?;
        let Some(arr) = self.arrays.get_mut(&which) else {
            return Ok(-1);
        };
        let row = arr.encode_string(&text);
        arr.items.push(row);
        Ok((arr.items.len() - 1) as i32)
    }

    fn array_push_array(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let which = vm.param(params_addr, 1)?;
        let input_addr = vm.param(params_addr, 2)?;
        let explicit_size = if argc >= 3 {
            vm.param(params_addr, 3)?
        } else {
            -1
        };
        let Some(arr) = self.arrays.get_mut(&which) else {
            return Ok(-1);
        };
        let count = if explicit_size >= 0 {
            (explicit_size as usize).min(arr.cellsize)
        } else {
            arr.cellsize
        };
        let mut row = vec![0; arr.cellsize];
        for (i, slot) in row.iter_mut().take(count).enumerate() {
            *slot = vm.read_cell(input_addr + (i as i32) * 4)?;
        }
        arr.items.push(row);
        Ok((arr.items.len() - 1) as i32)
    }

    fn array_get_cell(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let which = vm.param(params_addr, 1)?;
        let item = vm.param(params_addr, 2)?;
        let block = if argc >= 3 {
            vm.param(params_addr, 3)?.max(0) as usize
        } else {
            0
        };
        let Ok(idx) = usize::try_from(item) else {
            return Ok(0);
        };
        Ok(self
            .arrays
            .get(&which)
            .and_then(|a| a.items.get(idx))
            .and_then(|row| row.get(block))
            .copied()
            .unwrap_or(0))
    }

    fn array_get_string(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let item = vm.param(params_addr, 2)?;
        let out_addr = vm.param(params_addr, 3)?;
        let max_len = vm.param(params_addr, 4)?.max(0) as usize;
        let Ok(idx) = usize::try_from(item) else {
            return Ok(0);
        };
        let Some(row) = self.arrays.get(&which).and_then(|a| a.items.get(idx)) else {
            return Ok(0);
        };
        let s = CellArray::decode_string(row);
        let written = vm.set_amx_string(out_addr, &s, max_len)?;
        Ok(written as i32)
    }

    fn array_get_array(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let which = vm.param(params_addr, 1)?;
        let item = vm.param(params_addr, 2)?;
        let out_addr = vm.param(params_addr, 3)?;
        let explicit_size = if argc >= 4 {
            vm.param(params_addr, 4)?
        } else {
            -1
        };
        let Ok(idx) = usize::try_from(item) else {
            return Ok(0);
        };
        let Some(arr) = self.arrays.get(&which) else {
            return Ok(0);
        };
        let Some(row) = arr.items.get(idx) else {
            return Ok(0);
        };
        let count = if explicit_size >= 0 {
            (explicit_size as usize).min(row.len())
        } else {
            row.len()
        };
        for (i, &val) in row.iter().take(count).enumerate() {
            vm.write_cell(out_addr + (i as i32) * 4, val)?;
        }
        Ok(count as i32)
    }

    fn array_set_cell(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let which = vm.param(params_addr, 1)?;
        let item = vm.param(params_addr, 2)?;
        let val = vm.param(params_addr, 3)?;
        let block = if argc >= 4 {
            vm.param(params_addr, 4)?.max(0) as usize
        } else {
            0
        };
        let Ok(idx) = usize::try_from(item) else {
            return Ok(0);
        };
        if let Some(row) = self
            .arrays
            .get_mut(&which)
            .and_then(|a| a.items.get_mut(idx))
            && let Some(slot) = row.get_mut(block)
        {
            *slot = val;
            return Ok(1);
        }
        Ok(0)
    }

    fn array_set_string(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let item = vm.param(params_addr, 2)?;
        let text = vm.param_string(params_addr, 3)?;
        let Ok(idx) = usize::try_from(item) else {
            return Ok(0);
        };
        if let Some(arr) = self.arrays.get_mut(&which)
            && idx < arr.items.len()
        {
            arr.items[idx] = arr.encode_string(&text);
            return Ok(1);
        }
        Ok(0)
    }

    fn array_set_array(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let which = vm.param(params_addr, 1)?;
        let item = vm.param(params_addr, 2)?;
        let input_addr = vm.param(params_addr, 3)?;
        let explicit_size = if argc >= 4 {
            vm.param(params_addr, 4)?
        } else {
            -1
        };
        let Ok(idx) = usize::try_from(item) else {
            return Ok(0);
        };
        let Some(arr) = self.arrays.get_mut(&which) else {
            return Ok(0);
        };
        if idx >= arr.items.len() {
            return Ok(0);
        }
        let count = if explicit_size >= 0 {
            (explicit_size as usize).min(arr.cellsize)
        } else {
            arr.cellsize
        };
        let mut row = vec![0; arr.cellsize];
        for (i, slot) in row.iter_mut().take(count).enumerate() {
            *slot = vm.read_cell(input_addr + (i as i32) * 4)?;
        }
        arr.items[idx] = row;
        Ok(1)
    }

    fn array_insert_cell(
        &mut self,
        vm: &PawnVm,
        params_addr: i32,
        after: bool,
    ) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let item = vm.param(params_addr, 2)?;
        let val = vm.param(params_addr, 3)?;
        let Ok(idx) = usize::try_from(item) else {
            return Ok(0);
        };
        let Some(arr) = self.arrays.get_mut(&which) else {
            return Ok(0);
        };
        if idx >= arr.items.len() {
            return Ok(0);
        }
        let pos = if after { idx + 1 } else { idx };
        let mut row = vec![0; arr.cellsize];
        row[0] = val;
        arr.items.insert(pos, row);
        Ok(1)
    }

    fn array_insert_string(
        &mut self,
        vm: &PawnVm,
        params_addr: i32,
        after: bool,
    ) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let item = vm.param(params_addr, 2)?;
        let text = vm.param_string(params_addr, 3)?;
        let Ok(idx) = usize::try_from(item) else {
            return Ok(0);
        };
        let Some(arr) = self.arrays.get_mut(&which) else {
            return Ok(0);
        };
        if idx >= arr.items.len() {
            return Ok(0);
        }
        let pos = if after { idx + 1 } else { idx };
        let row = arr.encode_string(&text);
        arr.items.insert(pos, row);
        Ok(1)
    }

    fn array_insert_array(
        &mut self,
        vm: &PawnVm,
        params_addr: i32,
        after: bool,
    ) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let item = vm.param(params_addr, 2)?;
        let input_addr = vm.param(params_addr, 3)?;
        let Ok(idx) = usize::try_from(item) else {
            return Ok(0);
        };
        let Some(arr) = self.arrays.get_mut(&which) else {
            return Ok(0);
        };
        if idx >= arr.items.len() {
            return Ok(0);
        }
        let pos = if after { idx + 1 } else { idx };
        let mut row = vec![0; arr.cellsize];
        for (i, slot) in row.iter_mut().enumerate() {
            *slot = vm.read_cell(input_addr + (i as i32) * 4)?;
        }
        arr.items.insert(pos, row);
        Ok(1)
    }

    fn array_swap(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let i1 = vm.param(params_addr, 2)?;
        let i2 = vm.param(params_addr, 3)?;
        let (Ok(a), Ok(b)) = (usize::try_from(i1), usize::try_from(i2)) else {
            return Ok(0);
        };
        if let Some(arr) = self.arrays.get_mut(&which)
            && a < arr.items.len()
            && b < arr.items.len()
        {
            arr.items.swap(a, b);
            return Ok(1);
        }
        Ok(0)
    }

    fn array_delete_item(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let item = vm.param(params_addr, 2)?;
        let Ok(idx) = usize::try_from(item) else {
            return Ok(0);
        };
        if let Some(arr) = self.arrays.get_mut(&which)
            && idx < arr.items.len()
        {
            arr.items.remove(idx);
            return Ok(1);
        }
        Ok(0)
    }

    fn array_find_string(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let needle = vm.param_string(params_addr, 2)?;
        let Some(arr) = self.arrays.get(&which) else {
            return Ok(-1);
        };
        for (i, row) in arr.items.iter().enumerate() {
            if CellArray::decode_string(row) == needle {
                return Ok(i as i32);
            }
        }
        Ok(-1)
    }

    fn array_find_value(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let which = vm.param(params_addr, 1)?;
        let needle = vm.param(params_addr, 2)?;
        let Some(arr) = self.arrays.get(&which) else {
            return Ok(-1);
        };
        for (i, row) in arr.items.iter().enumerate() {
            if row.first().copied() == Some(needle) {
                return Ok(i as i32);
            }
        }
        Ok(-1)
    }

    // --- celltrie implementations ---

    fn trie_create(&mut self) -> Result<i32, AmxError> {
        let handle = self.alloc_trie_handle();
        self.tries.insert(handle, BTreeMap::new());
        Ok(handle)
    }

    fn trie_destroy(&mut self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let raw = vm.param(params_addr, 1)?;
        Ok(Self::resolve_destroy_handle(&mut self.tries, vm, raw))
    }

    fn trie_clear(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let handle = vm.param(params_addr, 1)?;
        if let Some(map) = self.tries.get_mut(&handle) {
            map.clear();
            Ok(1)
        } else {
            Ok(0)
        }
    }

    fn trie_key_exists(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let handle = vm.param(params_addr, 1)?;
        let key = vm.param_string(params_addr, 2)?;
        Ok(i32::from(
            self.tries
                .get(&handle)
                .is_some_and(|m| m.contains_key(&key)),
        ))
    }

    fn trie_delete_key(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let handle = vm.param(params_addr, 1)?;
        let key = vm.param_string(params_addr, 2)?;
        Ok(i32::from(
            self.tries
                .get_mut(&handle)
                .is_some_and(|m| m.remove(&key).is_some()),
        ))
    }

    fn trie_get_size(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let handle = vm.param(params_addr, 1)?;
        Ok(self.tries.get(&handle).map_or(0, |m| m.len() as i32))
    }

    fn trie_set_cell(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let handle = vm.param(params_addr, 1)?;
        let key = vm.param_string(params_addr, 2)?;
        let val = vm.param(params_addr, 3)?;
        let replace = argc < 4 || vm.param(params_addr, 4)? != 0;
        let Some(map) = self.tries.get_mut(&handle) else {
            return Ok(0);
        };
        if !replace && map.contains_key(&key) {
            return Ok(0);
        }
        map.insert(key, TrieValue::Cell(val));
        Ok(1)
    }

    fn trie_set_string(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let handle = vm.param(params_addr, 1)?;
        let key = vm.param_string(params_addr, 2)?;
        let val = vm.param_string(params_addr, 3)?;
        let replace = argc < 4 || vm.param(params_addr, 4)? != 0;
        let Some(map) = self.tries.get_mut(&handle) else {
            return Ok(0);
        };
        if !replace && map.contains_key(&key) {
            return Ok(0);
        }
        map.insert(key, TrieValue::Str(val));
        Ok(1)
    }

    fn trie_set_array(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let handle = vm.param(params_addr, 1)?;
        let key = vm.param_string(params_addr, 2)?;
        let buf_addr = vm.param(params_addr, 3)?;
        let size = vm.param(params_addr, 4)?.clamp(0, 4096) as usize;
        let replace = argc < 5 || vm.param(params_addr, 5)? != 0;
        let Some(map) = self.tries.get_mut(&handle) else {
            return Ok(0);
        };
        if !replace && map.contains_key(&key) {
            return Ok(0);
        }
        let mut cells = Vec::with_capacity(size);
        for i in 0..size {
            cells.push(vm.read_cell(buf_addr + (i as i32) * 4)?);
        }
        map.insert(key, TrieValue::Array(cells));
        Ok(1)
    }

    fn trie_get_cell(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let handle = vm.param(params_addr, 1)?;
        let key = vm.param_string(params_addr, 2)?;
        let out_addr = vm.param(params_addr, 3)?;
        let Some(TrieValue::Cell(val)) = self.tries.get(&handle).and_then(|m| m.get(&key)) else {
            return Ok(0);
        };
        vm.write_cell(out_addr, *val)?;
        Ok(1)
    }

    fn trie_get_string(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let handle = vm.param(params_addr, 1)?;
        let key = vm.param_string(params_addr, 2)?;
        let out_addr = vm.param(params_addr, 3)?;
        let max_len = vm.param(params_addr, 4)?.max(0) as usize;
        let Some(TrieValue::Str(s)) = self.tries.get(&handle).and_then(|m| m.get(&key)) else {
            return Ok(0);
        };
        let written = vm.set_amx_string(out_addr, s, max_len)?;
        if argc >= 5 {
            let size_addr = vm.param(params_addr, 5)?;
            if size_addr >= 0 {
                let _ = vm.write_cell(size_addr, written as i32);
            }
        }
        Ok(1)
    }

    fn trie_get_array(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let handle = vm.param(params_addr, 1)?;
        let key = vm.param_string(params_addr, 2)?;
        let out_addr = vm.param(params_addr, 3)?;
        let max_len = vm.param(params_addr, 4)?.max(0) as usize;
        let Some(TrieValue::Array(cells)) = self.tries.get(&handle).and_then(|m| m.get(&key))
        else {
            return Ok(0);
        };
        let count = cells.len().min(max_len);
        for (i, &val) in cells.iter().take(count).enumerate() {
            vm.write_cell(out_addr + (i as i32) * 4, val)?;
        }
        if argc >= 5 {
            let size_addr = vm.param(params_addr, 5)?;
            if size_addr >= 0 {
                let _ = vm.write_cell(size_addr, count as i32);
            }
        }
        Ok(1)
    }

    fn trie_snapshot_create(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let handle = vm.param(params_addr, 1)?;
        let Some(map) = self.tries.get(&handle) else {
            return Ok(0);
        };
        let keys: Vec<String> = map.keys().cloned().collect();
        let snap = self.alloc_snapshot_handle();
        self.snapshots.insert(snap, TrieSnapshot { keys });
        Ok(snap)
    }

    fn trie_snapshot_length(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let snap = vm.param(params_addr, 1)?;
        Ok(self.snapshots.get(&snap).map_or(0, |s| s.keys.len() as i32))
    }

    fn trie_snapshot_key_buf_size(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let snap = vm.param(params_addr, 1)?;
        let idx = vm.param(params_addr, 2)?;
        let Ok(i) = usize::try_from(idx) else {
            return Ok(0);
        };
        Ok(self
            .snapshots
            .get(&snap)
            .and_then(|s| s.keys.get(i))
            .map_or(0, |k| (k.len() + 1) as i32))
    }

    fn trie_snapshot_get_key(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let snap = vm.param(params_addr, 1)?;
        let idx = vm.param(params_addr, 2)?;
        let out_addr = vm.param(params_addr, 3)?;
        let max_len = vm.param(params_addr, 4)?.max(0) as usize;
        let Ok(i) = usize::try_from(idx) else {
            return Ok(0);
        };
        let Some(k) = self.snapshots.get(&snap).and_then(|s| s.keys.get(i)) else {
            return Ok(0);
        };
        let written = vm.set_amx_string(out_addr, k, max_len)?;
        Ok(written as i32)
    }

    fn trie_snapshot_destroy(
        &mut self,
        vm: &mut PawnVm,
        params_addr: i32,
    ) -> Result<i32, AmxError> {
        let raw = vm.param(params_addr, 1)?;
        Ok(Self::resolve_destroy_handle(&mut self.snapshots, vm, raw))
    }

    fn trie_iter_create(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let handle = vm.param(params_addr, 1)?;
        let Some(map) = self.tries.get(&handle) else {
            return Ok(0);
        };
        let entries: Vec<(String, TrieValue)> =
            map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let ih = self.alloc_iter_handle();
        self.iters.insert(ih, TrieIter { entries, pos: 0 });
        Ok(ih)
    }

    fn trie_iter_ended(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let ih = vm.param(params_addr, 1)?;
        let ended = self
            .iters
            .get(&ih)
            .is_none_or(|it| it.pos >= it.entries.len());
        Ok(i32::from(ended))
    }

    fn trie_iter_next(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let ih = vm.param(params_addr, 1)?;
        if let Some(it) = self.iters.get_mut(&ih)
            && it.pos < it.entries.len()
        {
            it.pos += 1;
            return Ok(1);
        }
        Ok(0)
    }

    fn trie_iter_get_key(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let ih = vm.param(params_addr, 1)?;
        let out_addr = vm.param(params_addr, 2)?;
        let max_len = vm.param(params_addr, 3)?.max(0) as usize;
        let Some((k, _)) = self.iters.get(&ih).and_then(|it| it.entries.get(it.pos)) else {
            return Ok(0);
        };
        let written = vm.set_amx_string(out_addr, k, max_len)?;
        Ok(written as i32)
    }

    fn trie_iter_get_size(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let ih = vm.param(params_addr, 1)?;
        Ok(self.iters.get(&ih).map_or(0, |it| it.entries.len() as i32))
    }

    fn trie_iter_get_cell(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let ih = vm.param(params_addr, 1)?;
        let out_addr = vm.param(params_addr, 2)?;
        let Some((_, TrieValue::Cell(val))) =
            self.iters.get(&ih).and_then(|it| it.entries.get(it.pos))
        else {
            return Ok(0);
        };
        vm.write_cell(out_addr, *val)?;
        Ok(1)
    }

    fn trie_iter_get_string(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let ih = vm.param(params_addr, 1)?;
        let out_addr = vm.param(params_addr, 2)?;
        let max_len = vm.param(params_addr, 3)?.max(0) as usize;
        let Some((_, TrieValue::Str(s))) =
            self.iters.get(&ih).and_then(|it| it.entries.get(it.pos))
        else {
            return Ok(0);
        };
        let written = vm.set_amx_string(out_addr, s, max_len)?;
        if argc >= 4 {
            let size_addr = vm.param(params_addr, 4)?;
            if size_addr >= 0 {
                let _ = vm.write_cell(size_addr, written as i32);
            }
        }
        Ok(1)
    }

    fn trie_iter_get_array(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let ih = vm.param(params_addr, 1)?;
        let out_addr = vm.param(params_addr, 2)?;
        let max_len = vm.param(params_addr, 3)?.max(0) as usize;
        let Some((_, TrieValue::Array(cells))) =
            self.iters.get(&ih).and_then(|it| it.entries.get(it.pos))
        else {
            return Ok(0);
        };
        let count = cells.len().min(max_len);
        for (i, &val) in cells.iter().take(count).enumerate() {
            vm.write_cell(out_addr + (i as i32) * 4, val)?;
        }
        if argc >= 4 {
            let size_addr = vm.param(params_addr, 4)?;
            if size_addr >= 0 {
                let _ = vm.write_cell(size_addr, count as i32);
            }
        }
        Ok(1)
    }

    fn trie_iter_destroy(&mut self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let raw = vm.param(params_addr, 1)?;
        Ok(Self::resolve_destroy_handle(&mut self.iters, vm, raw))
    }
}
