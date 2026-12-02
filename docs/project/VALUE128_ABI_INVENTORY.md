# Value128 ABI symbol inventory (Task 7)

**Date:** 2026-11-30
**Scope:** every `#[no_mangle] pub extern "C"` / `extern "sysv64"` symbol in
`rust/nrt/src/*.rs` whose Rust signature mentions `u64`.
**Decision source:** spec §"C ABI — full approval" and D-106 (`extern "sysv64"`
/ `CallConv::SystemV`, `Value128 = #[repr(C)] {lo, hi}`, 16 B / align 8).

## Classification rule

A `u64` is **value-carrying** when it encodes a *language value* crossing the
ABI: a boxed scalar/heap handle, a value word array (`*const u64`), or a value
out-param (`*mut u64`). Those symbols gain an additive `_v128` sibling in this
task; the original `u64` symbol stays untouched until Task 8 cutover.

A `u64` is an **opaque handle** / **non-value** when it identifies storage or
metadata rather than a value: the `list`/`dict`/instance/future/closure
*receiver* handle (the Task 3 bridges deliberately keep these as `u64` — see
`unrt_list_get_v128(list: u64, ...) -> Value128`), a raw scalar, a packed
offset pair, or a byte count. These stay `u64` and are **not** cloned into a
`_v128` sibling.

Symbols whose value word already exists from Tasks 2–3 are marked
**migrated (earlier task)**. The two scalar factories `unrt_int` / `unrt_float`
/ `unrt_bool` / `unrt_none` already *are* the post-cutover forms of
`unrt_obj_int` / `unrt_obj_float` / `unrt_obj_bool` / `unrt_obj_none`, so those
four legacy box factories are marked **covered** and need no new sibling.

`unrt_obj_int_v128(v: Value128) -> u64` and `unrt_obj_float_v128` are additive
Task 2 *bridges* whose `u64` return is a deliberately legacy boxed handle; the
name `_v128` is already occupied, so they stay as they are.

## Counts

| Classification | Count |
|---|---:|
| Value-carrying — new `_v128` sibling added in Task 7 | 52 |
| Value-carrying — legacy `u64` symbol with an existing `_v128` sibling (Tasks 2–3) | 8 |
| Value-carrying — `_v128` sibling whose own signature mentions `u64` | 10 |
| Value-carrying — covered by an earlier scalar factory | 4 |
| Opaque handle / non-value (no migration) | 4 |
| **Total `u64`-mentioning exported symbols** | **78** |

The 52 new siblings are spread over the six migration batches: native dispatch
5 (`native.rs` 1, `globals.rs` 2, `dynops.rs` 2), collections 22 (`list.rs` 16,
`dict.rs` 6), class 6 (`class.rs` 2, `closure.rs` 4), strings + object probes 11
(`strings.rs` 2, `obj.rs` 9), parallel 2 (`parallel.rs`), error 6 (`obj.rs`).

## Inventory

### `rust/nrt/src/obj.rs`

| Symbol (legacy signature) | Classification | Task 7 action |
|---|---|---|
| `unrt_obj_none() -> u64` | value-carrying (None box) | covered by `unrt_none() -> Value128` |
| `unrt_obj_int(v: i64) -> u64` | value-carrying (return) | covered by `unrt_int(v: i64) -> Value128` |
| `unrt_obj_float(v: f64) -> u64` | value-carrying (return) | covered by `unrt_float(v: f64) -> Value128` |
| `unrt_obj_bool(v: i64) -> u64` | value-carrying (return) | covered by `unrt_bool(v: i64) -> Value128` |
| `unrt_obj_int_v128(v: Value128) -> u64` | Task 2 bridge; legacy handle return | unchanged (name occupied) |
| `unrt_obj_float_v128(v: Value128) -> u64` | Task 2 bridge; legacy handle return | unchanged (name occupied) |
| `unrt_int_from_obj(p: u64) -> i64` | value-carrying (boxed scalar in) | `unrt_int_from_obj_v128(v: Value128) -> i64` |
| `unrt_float_from_obj(p: u64) -> f64` | value-carrying (boxed scalar in) | `unrt_float_from_obj_v128(v: Value128) -> f64` |
| `unrt_bool_from_obj(p: u64) -> i64` | value-carrying (boxed scalar in) | `unrt_bool_from_obj_v128(v: Value128) -> i64` |
| `unrt_obj_eq(a: u64, b: u64) -> i64` | value-carrying (two values in) | `unrt_obj_eq_v128(a: Value128, b: Value128) -> i64` |
| `unrt_obj_is_panic(p: u64) -> i64` | value-carrying (error value in) | `unrt_obj_is_panic_v128(v: Value128) -> i64` |
| `unrt_obj_is_err(p: u64) -> i64` | value-carrying (error value in) | `unrt_obj_is_err_v128(v: Value128) -> i64` |
| `unrt_obj_type_name(value: u64, name_ptr, name_len) -> i64` | value-carrying (value in) | `unrt_obj_type_name_v128(value: Value128, ..) -> i64` |
| `unrt_obj_field_at(value: u64, index: i64) -> u64` | value-carrying (value in, field value out) | `unrt_obj_field_at_v128(value: Value128, index: i64) -> Value128` |
| `unrt_type_is(value: u64, name_ptr, name_len) -> i64` | value-carrying (value in) | `unrt_type_is_v128(value: Value128, ..) -> i64` |
| `unrt_take_error() -> u64` | value-carrying (error out) | `unrt_take_error_v128() -> Value128` |
| `unrt_write_error(e: u64) -> u64` | value-carrying (error in) | `unrt_write_error_v128(e: Value128) -> Value128` |
| `unrt_make_int_div_zero() -> u64` | value-carrying (error out) | `unrt_make_int_div_zero_v128() -> Value128` |
| `unrt_make_mod_zero_panic() -> u64` | value-carrying (panic out) | `unrt_make_mod_zero_panic_v128() -> Value128` |
| `unrt_make_math_expected_pos() -> u64` | value-carrying (error out) | `unrt_make_math_expected_pos_v128() -> Value128` |
| `unrt_make_math_sqrt_neg() -> u64` | value-carrying (error out) | `unrt_make_math_sqrt_neg_v128() -> Value128` |
| `unrt_int(v: i64) -> Value128` | **no `u64` in signature** — reference only | none |
| `unrt_float(v: f64) -> Value128` | **no `u64` in signature** — reference only | none |
| `unrt_bool(v: i64) -> Value128` | **no `u64` in signature** — reference only | none |
| `unrt_none() -> Value128` | **no `u64` in signature** — reference only | none |

### `rust/nrt/src/list.rs`

| Symbol | Classification | Task 7 action |
|---|---|---|
| `unrt_len(o: u64) -> u64` | value-carrying (Int result; `o` opaque) | `unrt_len_v128(o: u64) -> Value128` |
| `unrt_list_len(list: u64) -> i64` | opaque handle (raw length result) | none |
| `unrt_list_new() -> u64` | value-carrying (new list out) | `unrt_list_new_v128() -> Value128` |
| `unrt_list_push(list: u64, item: u64) -> u64` | value-carrying (item + result) | migrated: `unrt_list_push_v128` |
| `unrt_list_get(list: u64, idx: i64) -> u64` | value-carrying (result) | migrated: `unrt_list_get_v128` |
| `unrt_match_seq_len(value: u64) -> i64` | value-carrying (sequence value in) | `unrt_match_seq_len_v128(value: Value128) -> i64` |
| `unrt_match_seq_get(value: u64, idx: i64) -> u64` | value-carrying (value in/out) | `unrt_match_seq_get_v128(value: Value128, idx: i64) -> Value128` |
| `unrt_list_get_int(list: u64, idx: i64) -> i64` | opaque handle (raw i64 result) | none |
| `unrt_list_set(list: u64, idx: i64, value: u64) -> u64` | value-carrying (value in/out) | migrated: `unrt_list_set_v128` |
| `unrt_list_set_int(list: u64, idx: i64, value: i64) -> u64` | value-carrying (self result) | `unrt_list_set_int_v128(list: u64, idx: i64, value: i64) -> Value128` |
| `unrt_list_pop(list: u64) -> u64` | value-carrying (result) | migrated: `unrt_list_pop_v128` |
| `unrt_list_pop_at(list: u64, idx: i64) -> u64` | value-carrying (result) | `unrt_list_pop_at_v128(list: u64, idx: i64) -> Value128` |
| `unrt_list_insert(list: u64, item: u64, idx: i64) -> u64` | value-carrying (item + self result) | `unrt_list_insert_v128(list: u64, item: Value128, idx: i64) -> Value128` |
| `unrt_list_reverse(list: u64) -> u64` | value-carrying (self result) | `unrt_list_reverse_v128(list: u64) -> Value128` |
| `unrt_list_sort(list: u64) -> u64` | value-carrying (self result) | `unrt_list_sort_v128(list: u64) -> Value128` |
| `unrt_list_contains(list: u64, item: u64) -> i64` | value-carrying (item in) | `unrt_list_contains_v128(list: u64, item: Value128) -> i64` |
| `unrt_list_index_of(list: u64, item: u64) -> i64` | value-carrying (item in) | `unrt_list_index_of_v128(list: u64, item: Value128) -> i64` |
| `unrt_list_from_ints(ptr: *const i64, len: i64) -> u64` | value-carrying (result) | `unrt_list_from_ints_v128(..) -> Value128` |
| `unrt_list_from_elems(ptr: *const u64, len: i64) -> u64` | value-carrying (word array in + result) | `unrt_list_from_elems_v128(ptr: *const Value128, len: i64) -> Value128` |
| `unrt_list_from_floats(ptr: *const f64, len: i64) -> u64` | value-carrying (result) | `unrt_list_from_floats_v128(..) -> Value128` |
| `unrt_list_repeat_int(value: i64, len: i64) -> u64` | value-carrying (result) | `unrt_list_repeat_int_v128(..) -> Value128` |
| `unrt_list_repeat_float(value: f64, len: i64) -> u64` | value-carrying (result) | `unrt_list_repeat_float_v128(..) -> Value128` |

### `rust/nrt/src/dict.rs`

| Symbol | Classification | Task 7 action |
|---|---|---|
| `unrt_dict_from_pairs(ptr: *const u64, len: i64) -> u64` | value-carrying (word array in + result) | `unrt_dict_from_pairs_v128(ptr: *const Value128, len: i64) -> Value128` |
| `unrt_dict_get(dict: u64, key: u64) -> u64` | value-carrying (key/result) | migrated: `unrt_dict_get_v128` |
| `unrt_dict_get_int(dict: u64, key: i64, err_out: *mut u64) -> i64` | value-carrying (out-param error value) | `unrt_dict_get_int_v128(dict: u64, key: i64, err_out: *mut Value128) -> i64` |
| `unrt_dict_set_int(dict: u64, key: i64, value: i64) -> u64` | value-carrying (self result) | `unrt_dict_set_int_v128(..) -> Value128` |
| `unrt_dict_keys(dict: u64) -> u64` | value-carrying (new list out) | `unrt_dict_keys_v128(dict: u64) -> Value128` |
| `unrt_dict_values(dict: u64) -> u64` | value-carrying (new list out) | `unrt_dict_values_v128(dict: u64) -> Value128` |
| `unrt_dict_clear(dict: u64) -> u64` | value-carrying (self result) | `unrt_dict_clear_v128(dict: u64) -> Value128` |
| `unrt_dict_set(dict: u64, key: u64, value: u64) -> u64` | value-carrying (key/value/result) | migrated: `unrt_dict_set_v128` |

### `rust/nrt/src/class.rs`

| Symbol | Classification | Task 7 action |
|---|---|---|
| `unrt_class_new(name_ptr, name_len, args: *const u64, argc) -> u64` | value-carrying (word array in + new instance) | `unrt_class_new_v128(.., args: *const Value128, ..) -> Value128` |
| `unrt_method_call(obj_handle: u64, name_ptr, name_len, args: *const u64, argc) -> u64` | value-carrying (word array in + result; receiver opaque) | `unrt_method_call_v128(.., args: *const Value128, ..) -> Value128` |
| `unrt_member_get(obj_handle: u64, ..) -> u64` | value-carrying (field result) | migrated: `unrt_member_get_v128` |
| `unrt_member_set(obj_handle: u64, .., value: u64) -> u64` | value-carrying (value in/out) | migrated: `unrt_member_set_v128` |

`nrt_freeze_classes`, `nrt_register_class`, `nrt_register_class_parent`,
`nrt_register_field`, `nrt_register_method` have no `u64` in their signatures
(ids are `i64`, pointers are `*const u8`/`usize`) — out of scope.

### `rust/nrt/src/closure.rs`

| Symbol | Classification | Task 7 action |
|---|---|---|
| `unrt_obj_closure(index: i64, captures_ptr: *const u64, count: usize) -> u64` | value-carrying (word array in + new closure) | `unrt_obj_closure_v128(.., captures_ptr: *const Value128, ..) -> Value128` |
| `unrt_is_callable(p: u64) -> i64` | value-carrying (callable value in) | `unrt_is_callable_v128(v: Value128) -> i64` |
| `unrt_arg_count(p: u64) -> i64` | value-carrying (callable value in) | `unrt_arg_count_v128(v: Value128) -> i64` |
| `unrt_call_obj(callable: u64, args: *const u64, argc: usize) -> u64` | value-carrying (word array in + result) | `unrt_call_obj_v128(callable: u64, args: *const Value128, argc: usize) -> Value128` |

`nrt_register_lambda` has no `u64` — out of scope.

### `rust/nrt/src/dynops.rs`

| Symbol | Classification | Task 7 action |
|---|---|---|
| `unrt_dyn_bin(op: i64, a: u64, b: u64) -> u64` | value-carrying (two values in, value out) | `unrt_dyn_bin_v128(op: i64, a: Value128, b: Value128) -> Value128` |
| `unrt_dyn_un(op: i64, a: u64) -> u64` | value-carrying | `unrt_dyn_un_v128(op: i64, a: Value128) -> Value128` |

### `rust/nrt/src/native.rs`

| Symbol | Classification | Task 7 action |
|---|---|---|
| `unrt_call_native(.., args: *const u64, argc: usize) -> u64` | value-carrying (word array in + result) | `unrt_call_native_v128(.., args: *const Value128, ..) -> Value128` |

### `rust/nrt/src/globals.rs`

| Symbol | Classification | Task 7 action |
|---|---|---|
| `unrt_global_get(index: i64) -> u64` | value-carrying (global value out) | `unrt_global_get_v128(index: i64) -> Value128` |
| `unrt_global_set(index: i64, value: u64) -> u64` | value-carrying (value in/out) | `unrt_global_set_v128(index: i64, value: Value128) -> Value128` |

`nrt_register_global` has no `u64` — out of scope. The A-10 concurrency note
(the `Mutex<Vec<u64>>` table and its documented last-writer divergence) is
unchanged: the v128 sibling only converts at the ABI boundary.

### `rust/nrt/src/strings.rs`

| Symbol | Classification | Task 7 action |
|---|---|---|
| `unrt_str_from_bytes(ptr: *const u8, len: usize) -> u64` | value-carrying (new Str out) | `unrt_str_from_bytes_v128(..) -> Value128` |
| `unrt_str_concat(a: u64, b: u64) -> u64` | value-carrying (two Str values in/out) | `unrt_str_concat_v128(a: Value128, b: Value128) -> Value128` |

### `rust/nrt/src/parallel.rs`

| Symbol | Classification | Task 7 action |
|---|---|---|
| `unrt_go(func_index: i64, caps: *const u64, cap_count: usize) -> u64` | value-carrying (word array in + future out) | `unrt_go_v128(.., caps: *const Value128, ..) -> Value128` |
| `unrt_wait(handle: u64, out_value: *mut u64, out_tag: *mut u64) -> i64` | value-carrying out-param | natcode plain-build parallel calls **`unrt_wait`** (not `unrt_wait_v128`); `unrt_wait.out_tag` stays `*mut u64`. Value128 sibling **`unrt_wait_v128(handle: u64, out_value: *mut Value128, out_tag: *mut u64) -> i64`**; `unrt_wait_v128` has **no generated-code caller** (only NRT-internal tests); `unrt_wait_v128.out_tag` stays `*mut u64` — tag code is not a value; **D-108 verbatim intentional exception**. Separate `rust/src/unrt.rs` `unrt_wait` (`extern "C"`, `*mut u64`, `unvm`/`--embed`) unchanged. **`unrt_wait_v128.out_tag *mut u8` NOT adopted** (Phase3 slice1 `rejected`; needs explicit D-108 superseding). |
| `unrt_trace(handle: u64, buf: *mut u8, cap: usize) -> u64` | non-value (`u64` is a byte count) | none |

### `rust/nrt/src/trace.rs`

| Symbol | Classification | Task 7 action |
|---|---|---|
| `nrt_take_error_site() -> u64` | non-value (packed `(start, len)` offsets) | none |

### `rust/nrt/src/math_native.rs`

All 18 `un_math_*` symbols take/return `f64` only — no `u64`, out of scope.
