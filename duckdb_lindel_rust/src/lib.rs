// duckdb_lindel_rust
// Copyright 2024 Rusty Conover <rusty@conover.me>
// Licensed under the MIT License
//
// Every function exported here returns `true` on success and `false` when it
// is given an argument combination it does not support. None of them panic:
// unwinding across an `extern "C"` boundary would abort the host process, so
// the C++ caller is responsible for turning `false` into a DuckDB exception.
//
// Results and sources are accessed with unaligned reads and writes because
// DuckDB's `uhugeint_t` is only guaranteed 8-byte alignment while Rust's
// `u128` requires 16.

use std::ffi::c_void;

// ---------------------------------------------------------------------------
// Fixed-mask SWAR Morton bit-interleaving and de-interleaving helpers.
//
// Upstream `morton-encoding 2.0.1` recomputes stage masks via a runtime loop
// inside `get_mask` when LLVM does not fold it. Using compile-time masks
// reduces 2D spread/compact to 5 stages (for up to 32-bit inputs) and 3D
// spread/compact to 4 stages (for up to 16-bit inputs), with zero branches or
// lookup tables.
// ---------------------------------------------------------------------------

// Spread the 32 bits of `x` into even bit positions 0, 2, ..., 62.
// Stage k (shift s = 16, 8, 4, 2, 1) halves each active block of 2*s bits and
// masks to keep low s bits in every 2*s-bit period:
//   s=16 -> 0x0000_FFFF_0000_FFFF (period 32, keep 16)
//   s=8  -> 0x00FF_00FF_00FF_00FF (period 16, keep 8)
//   s=4  -> 0x0F0F_0F0F_0F0F_0F0F (period 8,  keep 4)
//   s=2  -> 0x3333_3333_3333_3333 (period 4,  keep 2)
//   s=1  -> 0x5555_5555_5555_5555 (period 2,  keep 1)
#[inline(always)]
fn spread2_u64(x: u32) -> u64 {
    let mut v = x as u64;
    v = (v | (v << 16)) & 0x0000_FFFF_0000_FFFF;
    v = (v | (v << 8)) & 0x00FF_00FF_00FF_00FF;
    v = (v | (v << 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    v = (v | (v << 2)) & 0x3333_3333_3333_3333;
    v = (v | (v << 1)) & 0x5555_5555_5555_5555;
    v
}

// Inverse of `spread2_u64`: gather even bit positions 0, 2, ..., 62 into 0..31.
#[inline(always)]
fn compact2_u64(mut v: u64) -> u32 {
    v &= 0x5555_5555_5555_5555;
    v = (v | (v >> 1)) & 0x3333_3333_3333_3333;
    v = (v | (v >> 2)) & 0x0F0F_0F0F_0F0F_0F0F;
    v = (v | (v >> 4)) & 0x00FF_00FF_00FF_00FF;
    v = (v | (v >> 8)) & 0x0000_FFFF_0000_FFFF;
    v = (v | (v >> 16)) & 0x0000_0000_FFFF_FFFF;
    v as u32
}

// Spread the 16 bits of `x` into bit positions 0, 3, ..., 45 (48-bit window).
// Stage k (shift 2*s for s = 8, 4, 2, 1) halves each block inside 0..47 and
// keeps low s bits in every 3*s-bit period:
//   s=8 -> 0x0000_0000_FF00_00FF (period 24, keep 8)
//   s=4 -> 0x0000_00F0_0F00_F00F (period 12, keep 4)
//   s=2 -> 0x0000_0C30_C30C_30C3 (period 6,  keep 2)
//   s=1 -> 0x0000_2492_4924_9249 (period 3,  keep 1)
#[inline(always)]
fn spread3_u64(x: u16) -> u64 {
    let mut v = x as u64;
    v = (v | (v << 16)) & 0x0000_0000_FF00_00FF;
    v = (v | (v << 8)) & 0x0000_00F0_0F00_F00F;
    v = (v | (v << 4)) & 0x0000_0C30_C30C_30C3;
    v = (v | (v << 2)) & 0x0000_2492_4924_9249;
    v
}

// Inverse of `spread3_u64`: gather bit positions 0, 3, ..., 45 into 0..15.
#[inline(always)]
fn compact3_u64(mut v: u64) -> u16 {
    v &= 0x0000_2492_4924_9249;
    v = (v | (v >> 2)) & 0x0000_0C30_C30C_30C3;
    v = (v | (v >> 4)) & 0x0000_00F0_0F00_F00F;
    v = (v | (v >> 8)) & 0x0000_0000_FF00_00FF;
    v = (v | (v >> 16)) & 0x0000_0000_0000_FFFF;
    v as u16
}

#[inline(always)]
fn morton_encode_2d_u8(a: [u8; 2]) -> u16 {
    ((spread2_u64(a[0] as u32) << 1) | spread2_u64(a[1] as u32)) as u16
}

#[inline(always)]
fn morton_decode_2d_u8(key: u16) -> [u8; 2] {
    let k = key as u64;
    [compact2_u64(k >> 1) as u8, compact2_u64(k) as u8]
}

#[inline(always)]
fn morton_encode_2d_u16(a: [u16; 2]) -> u32 {
    ((spread2_u64(a[0] as u32) << 1) | spread2_u64(a[1] as u32)) as u32
}

#[inline(always)]
fn morton_decode_2d_u16(key: u32) -> [u16; 2] {
    let k = key as u64;
    [compact2_u64(k >> 1) as u16, compact2_u64(k) as u16]
}

#[inline(always)]
fn morton_encode_2d_u32(a: [u32; 2]) -> u64 {
    (spread2_u64(a[0]) << 1) | spread2_u64(a[1])
}

#[inline(always)]
fn morton_decode_2d_u32(key: u64) -> [u32; 2] {
    [compact2_u64(key >> 1), compact2_u64(key)]
}

#[inline(always)]
fn morton_encode_2d_u64(a: [u64; 2]) -> u128 {
    let hi = morton_encode_2d_u32([(a[0] >> 32) as u32, (a[1] >> 32) as u32]) as u128;
    let lo = morton_encode_2d_u32([a[0] as u32, a[1] as u32]) as u128;
    (hi << 64) | lo
}

#[inline(always)]
fn morton_decode_2d_u64(key: u128) -> [u64; 2] {
    let [hx, hy] = morton_decode_2d_u32((key >> 64) as u64);
    let [lx, ly] = morton_decode_2d_u32(key as u64);
    [
        ((hx as u64) << 32) | (lx as u64),
        ((hy as u64) << 32) | (ly as u64),
    ]
}

#[inline(always)]
fn morton_encode_3d_u8(a: [u8; 3]) -> u32 {
    ((spread3_u64(a[0] as u16) << 2) | (spread3_u64(a[1] as u16) << 1) | spread3_u64(a[2] as u16))
        as u32
}

#[inline(always)]
fn morton_decode_3d_u8(key: u32) -> [u8; 3] {
    let k = key as u64;
    [
        compact3_u64(k >> 2) as u8,
        compact3_u64(k >> 1) as u8,
        compact3_u64(k) as u8,
    ]
}

#[inline(always)]
fn morton_encode_3d_u16(a: [u16; 3]) -> u64 {
    (spread3_u64(a[0]) << 2) | (spread3_u64(a[1]) << 1) | spread3_u64(a[2])
}

#[inline(always)]
fn morton_decode_3d_u16(key: u64) -> [u16; 3] {
    [
        compact3_u64(key >> 2),
        compact3_u64(key >> 1),
        compact3_u64(key),
    ]
}

// ---------------------------------------------------------------------------
// 2D Hilbert curve fast paths matching `lindel 0.1.1`'s Skilling convention.
//
// In 2D, Skilling's orientation transform has 4 states `(swap, invert)` where
// `swap` exchanges `(x, y)` and `invert` complements both bits:
//   xp = (swap ? y : x) ^ invert
//   yp = (swap ? x : y) ^ invert
//   quadrant q = (xp << 1) | (xp ^ yp)   // (0,0)->0, (0,1)->1, (1,1)->2, (1,0)->3
//   next_swap   = swap ^ !yp
//   next_invert = invert ^ (xp & !yp)
//
// Encoding composes 4 bit steps at a time using a 2 KiB compile-time table
// (4 states x 256 nibble pairs, 0 branches).
// Decoding is purely branchless with zero tables: after de-interleaving
// `(xp, q0)` with `compact2_u64`, the per-bit toggles `!yp` and `xp & !yp`
// depend only on `(xp, q0)`, so cumulative `(swap, invert)` at every bit is
// computed in O(log W) via two right-shift prefix-XORs.
// ---------------------------------------------------------------------------

const HILBERT_2D_ENC_4BIT: [u16; 1024] = {
    let mut table = [0u16; 1024];
    let mut state = 0usize;
    while state < 4 {
        let mut idx = 0usize;
        while idx < 256 {
            let x4 = (idx >> 4) & 0xF;
            let y4 = idx & 0xF;
            let mut swap = (state >> 1) & 1;
            let mut invert = state & 1;
            let mut out = 0u16;
            let mut bit = 4usize;
            while bit > 0 {
                bit -= 1;
                let xb = (x4 >> bit) & 1;
                let yb = (y4 >> bit) & 1;
                let xp = (if swap != 0 { yb } else { xb }) ^ invert;
                let yp = (if swap != 0 { xb } else { yb }) ^ invert;
                let q = ((xp << 1) | (xp ^ yp)) as u16;
                out = (out << 2) | q;
                let ny = 1 - yp;
                swap ^= ny;
                invert ^= xp & ny;
            }
            let next_state = ((swap << 1) | invert) as u16;
            table[(state << 8) | idx] = (next_state << 8) | out;
            idx += 1;
        }
        state += 1;
    }
    table
};

#[inline(always)]
fn hilbert_encode_2d_u8(a: [u8; 2]) -> u16 {
    let x = a[0] as usize;
    let y = a[1] as usize;
    let e0 = HILBERT_2D_ENC_4BIT[((x >> 4) << 4) | (y >> 4)];
    let state = (e0 as usize) & 0x300;
    let e1 = HILBERT_2D_ENC_4BIT[state | ((x & 0xF) << 4) | (y & 0xF)];
    ((e0 & 0xFF) << 8) | (e1 & 0xFF)
}

#[inline(always)]
fn hilbert_encode_2d_u16(a: [u16; 2]) -> u32 {
    let x = a[0];
    let y = a[1];
    let mut state = 0usize;
    let mut h = 0u32;
    let mut shift = 12u32;
    loop {
        let idx = ((((x >> shift) & 0xF) << 4) | ((y >> shift) & 0xF)) as usize;
        let entry = HILBERT_2D_ENC_4BIT[state | idx];
        state = (entry as usize) & 0x300;
        h = (h << 8) | ((entry & 0xFF) as u32);
        if shift == 0 {
            break;
        }
        shift -= 4;
    }
    h
}

#[inline(always)]
fn hilbert_encode_2d_u32(a: [u32; 2]) -> u64 {
    let x = a[0];
    let y = a[1];
    let mut state = 0usize;
    let mut h = 0u64;
    let mut shift = 28u32;
    loop {
        let idx = ((((x >> shift) & 0xF) << 4) | ((y >> shift) & 0xF)) as usize;
        let entry = HILBERT_2D_ENC_4BIT[state | idx];
        state = (entry as usize) & 0x300;
        h = (h << 8) | ((entry & 0xFF) as u64);
        if shift == 0 {
            break;
        }
        shift -= 4;
    }
    h
}

#[inline(always)]
fn hilbert_encode_2d_u64(a: [u64; 2]) -> u128 {
    let x = a[0];
    let y = a[1];
    let mut state = 0usize;
    let mut h = 0u128;
    let mut shift = 60u32;
    loop {
        let idx = ((((x >> shift) & 0xF) << 4) | ((y >> shift) & 0xF)) as usize;
        let entry = HILBERT_2D_ENC_4BIT[state | idx];
        state = (entry as usize) & 0x300;
        h = (h << 8) | ((entry & 0xFF) as u128);
        if shift == 0 {
            break;
        }
        shift -= 4;
    }
    h
}

#[inline(always)]
fn hilbert_decode_2d_u8(key: u16) -> [u8; 2] {
    let [xp, q0] = morton_decode_2d_u8(key);
    let ny = !(xp ^ q0);
    let mut swap = ny >> 1;
    let mut invert = (xp & ny) >> 1;
    swap ^= swap >> 1;
    swap ^= swap >> 2;
    swap ^= swap >> 4;
    invert ^= invert >> 1;
    invert ^= invert >> 2;
    invert ^= invert >> 4;
    let x = xp ^ (swap & q0) ^ invert;
    let y = x ^ q0;
    [x, y]
}

#[inline(always)]
fn hilbert_decode_2d_u16(key: u32) -> [u16; 2] {
    let [xp, q0] = morton_decode_2d_u16(key);
    let ny = !(xp ^ q0);
    let mut swap = ny >> 1;
    let mut invert = (xp & ny) >> 1;
    swap ^= swap >> 1;
    swap ^= swap >> 2;
    swap ^= swap >> 4;
    swap ^= swap >> 8;
    invert ^= invert >> 1;
    invert ^= invert >> 2;
    invert ^= invert >> 4;
    invert ^= invert >> 8;
    let x = xp ^ (swap & q0) ^ invert;
    let y = x ^ q0;
    [x, y]
}

#[inline(always)]
fn hilbert_decode_2d_u32(key: u64) -> [u32; 2] {
    let [xp, q0] = morton_decode_2d_u32(key);
    let ny = !(xp ^ q0);
    let mut swap = ny >> 1;
    let mut invert = (xp & ny) >> 1;
    swap ^= swap >> 1;
    swap ^= swap >> 2;
    swap ^= swap >> 4;
    swap ^= swap >> 8;
    swap ^= swap >> 16;
    invert ^= invert >> 1;
    invert ^= invert >> 2;
    invert ^= invert >> 4;
    invert ^= invert >> 8;
    invert ^= invert >> 16;
    let x = xp ^ (swap & q0) ^ invert;
    let y = x ^ q0;
    [x, y]
}

#[inline(always)]
fn hilbert_decode_2d_u64(key: u128) -> [u64; 2] {
    let [xp, q0] = morton_decode_2d_u64(key);
    let ny = !(xp ^ q0);
    let mut swap = ny >> 1;
    let mut invert = (xp & ny) >> 1;
    swap ^= swap >> 1;
    swap ^= swap >> 2;
    swap ^= swap >> 4;
    swap ^= swap >> 8;
    swap ^= swap >> 16;
    swap ^= swap >> 32;
    invert ^= invert >> 1;
    invert ^= invert >> 2;
    invert ^= invert >> 4;
    invert ^= invert >> 8;
    invert ^= invert >> 16;
    invert ^= invert >> 32;
    let x = xp ^ (swap & q0) ^ invert;
    let y = x ^ q0;
    [x, y]
}

/// Decode one encoded key into `dest_len` coordinates of `element_bit_width`
/// bits each.
///
/// `encoding_type` is 0 for Hilbert and 1 for Morton. `src` must point at an
/// unsigned integer of the width the encoder produced for that combination and
/// `dest` at space for `dest_len` unsigned integers of `element_bit_width`.
///
/// # Safety
///
/// `src` and `dest` must be valid for the reads and writes described above.
#[no_mangle]
pub unsafe extern "C" fn perform_decode(
    encoding_type: u8,
    element_bit_width: u8,
    src: *const c_void,
    dest: *mut c_void,
    dest_len: usize,
) -> bool {
    if src.is_null() || dest.is_null() {
        return false;
    }

    macro_rules! write_array {
        ($dest_type:ty, $values:expr) => {{
            let dest_ptr = dest as *mut $dest_type;
            for (i, value) in $values.iter().enumerate() {
                dest_ptr.add(i).write_unaligned(*value);
            }
            true
        }};
    }

    macro_rules! decode_and_copy {
        ($dest_type:ty, $src_type:ty, $len:expr) => {{
            let key = (src as *const $src_type).read_unaligned();
            let values: [$dest_type; $len] = match encoding_type {
                0 => lindel::hilbert_decode(key),
                1 => lindel::morton_decode(key),
                _ => return false,
            };
            write_array!($dest_type, values)
        }};
    }

    match element_bit_width {
        8 => match dest_len {
            1 => decode_and_copy!(u8, u8, 1),
            2 => {
                let key = (src as *const u16).read_unaligned();
                let values = match encoding_type {
                    0 => hilbert_decode_2d_u8(key),
                    1 => morton_decode_2d_u8(key),
                    _ => return false,
                };
                write_array!(u8, values)
            }
            3 => {
                let key = (src as *const u32).read_unaligned();
                let values = match encoding_type {
                    0 => lindel::hilbert_decode(key),
                    1 => morton_decode_3d_u8(key),
                    _ => return false,
                };
                write_array!(u8, values)
            }
            4 => decode_and_copy!(u8, u32, 4),
            5 => decode_and_copy!(u8, u64, 5),
            6 => decode_and_copy!(u8, u64, 6),
            7 => decode_and_copy!(u8, u64, 7),
            8 => decode_and_copy!(u8, u64, 8),
            9 => decode_and_copy!(u8, u128, 9),
            10 => decode_and_copy!(u8, u128, 10),
            11 => decode_and_copy!(u8, u128, 11),
            12 => decode_and_copy!(u8, u128, 12),
            13 => decode_and_copy!(u8, u128, 13),
            14 => decode_and_copy!(u8, u128, 14),
            15 => decode_and_copy!(u8, u128, 15),
            16 => decode_and_copy!(u8, u128, 16),
            _ => false,
        },
        16 => match dest_len {
            1 => decode_and_copy!(u16, u16, 1),
            2 => {
                let key = (src as *const u32).read_unaligned();
                let values = match encoding_type {
                    0 => hilbert_decode_2d_u16(key),
                    1 => morton_decode_2d_u16(key),
                    _ => return false,
                };
                write_array!(u16, values)
            }
            3 => {
                let key = (src as *const u64).read_unaligned();
                let values = match encoding_type {
                    0 => lindel::hilbert_decode(key),
                    1 => morton_decode_3d_u16(key),
                    _ => return false,
                };
                write_array!(u16, values)
            }
            4 => decode_and_copy!(u16, u64, 4),
            5 => decode_and_copy!(u16, u128, 5),
            6 => decode_and_copy!(u16, u128, 6),
            7 => decode_and_copy!(u16, u128, 7),
            8 => decode_and_copy!(u16, u128, 8),
            _ => false,
        },
        32 => match dest_len {
            1 => decode_and_copy!(u32, u32, 1),
            2 => {
                let key = (src as *const u64).read_unaligned();
                let values = match encoding_type {
                    0 => hilbert_decode_2d_u32(key),
                    1 => morton_decode_2d_u32(key),
                    _ => return false,
                };
                write_array!(u32, values)
            }
            3 => decode_and_copy!(u32, u128, 3),
            4 => decode_and_copy!(u32, u128, 4),
            _ => false,
        },
        64 => match dest_len {
            1 => decode_and_copy!(u64, u64, 1),
            2 => {
                let key = (src as *const u128).read_unaligned();
                let values = match encoding_type {
                    0 => hilbert_decode_2d_u64(key),
                    1 => morton_decode_2d_u64(key),
                    _ => return false,
                };
                write_array!(u64, values)
            }
            _ => false,
        },
        _ => false,
    }
}

// Encode `$args` (a slice) as an `[_; $n]` array with `$function` and store the
// key as `$out` at `$result`.
macro_rules! encode_and_store {
    ($function:path, $args:expr, $result:expr, $n:literal, $out:ty) => {{
        match <[_; $n]>::try_from($args) {
            Ok(array) => {
                let key: $out = $function(array);
                ($result as *mut $out).write_unaligned(key);
                true
            }
            Err(_) => false,
        }
    }};
}

// Generate one exported encoder for coordinates of type `$elem`.
//
// Each `$n => ($out, $fn)` entry maps a coordinate count to its key type and
// encoder function; any other count is rejected.
macro_rules! generic_encode {
    ($func_name:ident, $elem:ty, { $($n:literal => ($out:ty, $function:path)),+ $(,)? }) => {
        /// Encode `len` coordinates read from `ptr` and write the key to `result`.
        ///
        /// Returns `false` (and writes nothing) for an unsupported `len` or a
        /// null pointer.
        ///
        /// # Safety
        ///
        /// `ptr` must be valid for reading `len` elements of this width and
        /// `result` valid for writing the resulting key.
        #[no_mangle]
        pub unsafe extern "C" fn $func_name(
            ptr: *const $elem,
            len: usize,
            result: *mut c_void,
        ) -> bool {
            if ptr.is_null() || result.is_null() {
                return false;
            }
            let args = std::slice::from_raw_parts(ptr, len);
            match len {
                $($n => encode_and_store!($function, args, result, $n, $out),)+
                _ => false,
            }
        }
    };
}

generic_encode!(hilbert_encode_u8_var, u8, {
    1 => (u8, lindel::hilbert_encode),
    2 => (u16, hilbert_encode_2d_u8),
    3 => (u32, lindel::hilbert_encode),
    4 => (u32, lindel::hilbert_encode),
    5 => (u64, lindel::hilbert_encode),
    6 => (u64, lindel::hilbert_encode),
    7 => (u64, lindel::hilbert_encode),
    8 => (u64, lindel::hilbert_encode),
    9 => (u128, lindel::hilbert_encode),
    10 => (u128, lindel::hilbert_encode),
    11 => (u128, lindel::hilbert_encode),
    12 => (u128, lindel::hilbert_encode),
    13 => (u128, lindel::hilbert_encode),
    14 => (u128, lindel::hilbert_encode),
    15 => (u128, lindel::hilbert_encode),
    16 => (u128, lindel::hilbert_encode),
});

generic_encode!(morton_encode_u8_var, u8, {
    1 => (u8, lindel::morton_encode),
    2 => (u16, morton_encode_2d_u8),
    3 => (u32, morton_encode_3d_u8),
    4 => (u32, lindel::morton_encode),
    5 => (u64, lindel::morton_encode),
    6 => (u64, lindel::morton_encode),
    7 => (u64, lindel::morton_encode),
    8 => (u64, lindel::morton_encode),
    9 => (u128, lindel::morton_encode),
    10 => (u128, lindel::morton_encode),
    11 => (u128, lindel::morton_encode),
    12 => (u128, lindel::morton_encode),
    13 => (u128, lindel::morton_encode),
    14 => (u128, lindel::morton_encode),
    15 => (u128, lindel::morton_encode),
    16 => (u128, lindel::morton_encode),
});

generic_encode!(hilbert_encode_u16_var, u16, {
    1 => (u16, lindel::hilbert_encode),
    2 => (u32, hilbert_encode_2d_u16),
    3 => (u64, lindel::hilbert_encode),
    4 => (u64, lindel::hilbert_encode),
    5 => (u128, lindel::hilbert_encode),
    6 => (u128, lindel::hilbert_encode),
    7 => (u128, lindel::hilbert_encode),
    8 => (u128, lindel::hilbert_encode),
});

generic_encode!(morton_encode_u16_var, u16, {
    1 => (u16, lindel::morton_encode),
    2 => (u32, morton_encode_2d_u16),
    3 => (u64, morton_encode_3d_u16),
    4 => (u64, lindel::morton_encode),
    5 => (u128, lindel::morton_encode),
    6 => (u128, lindel::morton_encode),
    7 => (u128, lindel::morton_encode),
    8 => (u128, lindel::morton_encode),
});

generic_encode!(hilbert_encode_u32_var, u32, {
    1 => (u32, lindel::hilbert_encode),
    2 => (u64, hilbert_encode_2d_u32),
    3 => (u128, lindel::hilbert_encode),
    4 => (u128, lindel::hilbert_encode),
});

generic_encode!(morton_encode_u32_var, u32, {
    1 => (u32, lindel::morton_encode),
    2 => (u64, morton_encode_2d_u32),
    3 => (u128, lindel::morton_encode),
    4 => (u128, lindel::morton_encode),
});

generic_encode!(hilbert_encode_u64_var, u64, {
    1 => (u64, lindel::hilbert_encode),
    2 => (u128, hilbert_encode_2d_u64),
});

generic_encode!(morton_encode_u64_var, u64, {
    1 => (u64, lindel::morton_encode),
    2 => (u128, morton_encode_2d_u64),
});

#[cfg(test)]
mod tests {
    use super::*;

    fn next_u64(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    // Encode `input` with `encoder`, decode it with `perform_decode` and
    // check the coordinates survive the roundtrip.
    macro_rules! roundtrip {
        ($encoder:ident, $encoding:expr, $elem:ty, $key:ty, $bits:expr, $input:expr) => {{
            let input: Vec<$elem> = $input;
            let mut key: $key = 0;
            assert!(unsafe {
                $encoder(
                    input.as_ptr(),
                    input.len(),
                    &mut key as *mut $key as *mut c_void,
                )
            });
            let mut output: Vec<$elem> = vec![0; input.len()];
            assert!(unsafe {
                perform_decode(
                    $encoding,
                    $bits,
                    &key as *const $key as *const c_void,
                    output.as_mut_ptr() as *mut c_void,
                    output.len(),
                )
            });
            assert_eq!(input, output);
        }};
    }

    #[test]
    fn roundtrips_every_width() {
        for (encoding, h) in [(0u8, true), (1u8, false)] {
            if h {
                roundtrip!(
                    hilbert_encode_u8_var,
                    encoding,
                    u8,
                    u128,
                    8,
                    (1..=16).collect()
                );
                roundtrip!(
                    hilbert_encode_u16_var,
                    encoding,
                    u16,
                    u64,
                    16,
                    vec![1, 65535, 7]
                );
                roundtrip!(
                    hilbert_encode_u32_var,
                    encoding,
                    u32,
                    u128,
                    32,
                    vec![u32::MAX, 0, 9, 1]
                );
                roundtrip!(
                    hilbert_encode_u64_var,
                    encoding,
                    u64,
                    u128,
                    64,
                    vec![u64::MAX, 3]
                );
            } else {
                roundtrip!(
                    morton_encode_u8_var,
                    encoding,
                    u8,
                    u128,
                    8,
                    (1..=16).collect()
                );
                roundtrip!(
                    morton_encode_u16_var,
                    encoding,
                    u16,
                    u64,
                    16,
                    vec![1, 65535, 7]
                );
                roundtrip!(
                    morton_encode_u32_var,
                    encoding,
                    u32,
                    u128,
                    32,
                    vec![u32::MAX, 0, 9, 1]
                );
                roundtrip!(
                    morton_encode_u64_var,
                    encoding,
                    u64,
                    u128,
                    64,
                    vec![u64::MAX, 3]
                );
            }
        }
    }

    #[test]
    fn rejects_unsupported_arguments_without_panicking() {
        let input = [0u64; 3];
        let mut key = 0u128;
        let out = &mut key as *mut u128 as *mut c_void;
        assert!(!unsafe { hilbert_encode_u64_var(input.as_ptr(), 3, out) });
        assert!(!unsafe { morton_encode_u64_var(std::ptr::null(), 1, out) });

        let mut dest = [0u64; 3];
        let src = &key as *const u128 as *const c_void;
        let dest_ptr = dest.as_mut_ptr() as *mut c_void;
        assert!(!unsafe { perform_decode(0, 64, src, dest_ptr, 3) });
        assert!(!unsafe { perform_decode(2, 64, src, dest_ptr, 1) });
        assert!(!unsafe { perform_decode(2, 32, src, dest_ptr, 2) });
        assert!(!unsafe { perform_decode(2, 16, src, dest_ptr, 3) });
        assert!(!unsafe { perform_decode(0, 12, src, dest_ptr, 1) });
    }

    #[test]
    fn writes_keys_to_unaligned_destinations() {
        let input = [u64::MAX, 1];
        let mut buffer = [0u8; 24];
        let unaligned = unsafe { buffer.as_mut_ptr().add(1) } as *mut c_void;
        assert!(unsafe { hilbert_encode_u64_var(input.as_ptr(), 2, unaligned) });
        let mut output = [0u64; 2];
        assert!(unsafe {
            perform_decode(
                0,
                64,
                unaligned as *const c_void,
                output.as_mut_ptr() as *mut c_void,
                2,
            )
        });
        assert_eq!(input, output);

        let input32 = [0xDEAD_BEEFu32, 0x0FAC_ADE5u32];
        assert!(unsafe { morton_encode_u32_var(input32.as_ptr(), 2, unaligned) });
        let mut out32 = [0u32; 2];
        assert!(unsafe {
            perform_decode(
                1,
                32,
                unaligned as *const c_void,
                out32.as_mut_ptr() as *mut c_void,
                2,
            )
        });
        assert_eq!(input32, out32);

        let input16 = [0x1234u16, 0x5678, 0x9ABC];
        assert!(unsafe { morton_encode_u16_var(input16.as_ptr(), 3, unaligned) });
        let mut out16 = [0u16; 3];
        assert!(unsafe {
            perform_decode(
                1,
                16,
                unaligned as *const c_void,
                out16.as_mut_ptr() as *mut c_void,
                3,
            )
        });
        assert_eq!(input16, out16);
    }

    #[test]
    fn fast_2d_u8_matches_lindel_exhaustively() {
        for x in 0..=u8::MAX {
            for y in 0..=u8::MAX {
                let pt = [x, y];
                let hk: u16 = lindel::hilbert_encode(pt);
                let mut got_hk = 0u16;
                assert!(unsafe {
                    hilbert_encode_u8_var(pt.as_ptr(), 2, &mut got_hk as *mut u16 as *mut c_void)
                });
                assert_eq!(got_hk, hk);
                let mut dec_h = [0u8; 2];
                assert!(unsafe {
                    perform_decode(
                        0,
                        8,
                        &hk as *const u16 as *const c_void,
                        dec_h.as_mut_ptr() as *mut c_void,
                        2,
                    )
                });
                assert_eq!(dec_h, pt);

                let mk: u16 = lindel::morton_encode(pt);
                let mut got_mk = 0u16;
                assert!(unsafe {
                    morton_encode_u8_var(pt.as_ptr(), 2, &mut got_mk as *mut u16 as *mut c_void)
                });
                assert_eq!(got_mk, mk);
                let mut dec_m = [0u8; 2];
                assert!(unsafe {
                    perform_decode(
                        1,
                        8,
                        &mk as *const u16 as *const c_void,
                        dec_m.as_mut_ptr() as *mut c_void,
                        2,
                    )
                });
                assert_eq!(dec_m, pt);
            }
        }
    }

    #[test]
    fn fast_2d_and_3d_paths_match_lindel_across_boundaries_and_random_inputs() {
        let mut rng = 0x2027_0102_cafe_0011u64;

        // 2D u16 Hilbert & Morton
        let u16_edges = [
            0u16,
            1,
            2,
            0x00FF,
            0x0100,
            0x5555,
            0xAAAA,
            0x7FFF,
            0x8000,
            u16::MAX,
        ];
        for &x in &u16_edges {
            for &y in &u16_edges {
                let pt = [x, y];
                let mut hk = 0u32;
                assert!(unsafe {
                    hilbert_encode_u16_var(pt.as_ptr(), 2, &mut hk as *mut u32 as *mut c_void)
                });
                assert_eq!(hk, lindel::hilbert_encode(pt));
                let mut dh = [0u16; 2];
                assert!(unsafe {
                    perform_decode(
                        0,
                        16,
                        &hk as *const u32 as *const c_void,
                        dh.as_mut_ptr() as *mut c_void,
                        2,
                    )
                });
                assert_eq!(dh, pt);

                let mut mk = 0u32;
                assert!(unsafe {
                    morton_encode_u16_var(pt.as_ptr(), 2, &mut mk as *mut u32 as *mut c_void)
                });
                assert_eq!(mk, lindel::morton_encode(pt));
                let mut dm = [0u16; 2];
                assert!(unsafe {
                    perform_decode(
                        1,
                        16,
                        &mk as *const u32 as *const c_void,
                        dm.as_mut_ptr() as *mut c_void,
                        2,
                    )
                });
                assert_eq!(dm, pt);
            }
        }

        // 3D u8 & u16 Morton
        for _ in 0..4096 {
            let r = next_u64(&mut rng);
            let pt8 = [r as u8, (r >> 8) as u8, (r >> 16) as u8];
            let mut k8 = 0u32;
            assert!(unsafe {
                morton_encode_u8_var(pt8.as_ptr(), 3, &mut k8 as *mut u32 as *mut c_void)
            });
            assert_eq!(k8, lindel::morton_encode(pt8));
            let mut d8 = [0u8; 3];
            assert!(unsafe {
                perform_decode(
                    1,
                    8,
                    &k8 as *const u32 as *const c_void,
                    d8.as_mut_ptr() as *mut c_void,
                    3,
                )
            });
            assert_eq!(d8, pt8);

            let pt16 = [r as u16, (r >> 16) as u16, (r >> 32) as u16];
            let mut k16 = 0u64;
            assert!(unsafe {
                morton_encode_u16_var(pt16.as_ptr(), 3, &mut k16 as *mut u64 as *mut c_void)
            });
            assert_eq!(k16, lindel::morton_encode(pt16));
            let mut d16 = [0u16; 3];
            assert!(unsafe {
                perform_decode(
                    1,
                    16,
                    &k16 as *const u64 as *const c_void,
                    d16.as_mut_ptr() as *mut c_void,
                    3,
                )
            });
            assert_eq!(d16, pt16);
        }

        // 2D u32 Hilbert & Morton: boundary grid + random samples
        let u32_edges = [
            0u32,
            1,
            0x0000_FFFF,
            0x0001_0000,
            0x5555_5555,
            0xAAAA_AAAA,
            0x7FFF_FFFF,
            0x8000_0000,
            u32::MAX,
        ];
        for &x in &u32_edges {
            for &y in &u32_edges {
                let pt = [x, y];
                let mut hk = 0u64;
                assert!(unsafe {
                    hilbert_encode_u32_var(pt.as_ptr(), 2, &mut hk as *mut u64 as *mut c_void)
                });
                assert_eq!(hk, lindel::hilbert_encode(pt));
                let mut dh = [0u32; 2];
                assert!(unsafe {
                    perform_decode(
                        0,
                        32,
                        &hk as *const u64 as *const c_void,
                        dh.as_mut_ptr() as *mut c_void,
                        2,
                    )
                });
                assert_eq!(dh, pt);

                let mut mk = 0u64;
                assert!(unsafe {
                    morton_encode_u32_var(pt.as_ptr(), 2, &mut mk as *mut u64 as *mut c_void)
                });
                assert_eq!(mk, lindel::morton_encode(pt));
                let mut dm = [0u32; 2];
                assert!(unsafe {
                    perform_decode(
                        1,
                        32,
                        &mk as *const u64 as *const c_void,
                        dm.as_mut_ptr() as *mut c_void,
                        2,
                    )
                });
                assert_eq!(dm, pt);
            }
        }
        for _ in 0..8192 {
            let r = next_u64(&mut rng);
            let pt = [r as u32, (r >> 32) as u32];
            let mut hk = 0u64;
            assert!(unsafe {
                hilbert_encode_u32_var(pt.as_ptr(), 2, &mut hk as *mut u64 as *mut c_void)
            });
            assert_eq!(hk, lindel::hilbert_encode(pt));
            let mut dh = [0u32; 2];
            assert!(unsafe {
                perform_decode(
                    0,
                    32,
                    &hk as *const u64 as *const c_void,
                    dh.as_mut_ptr() as *mut c_void,
                    2,
                )
            });
            assert_eq!(dh, pt);

            let mut mk = 0u64;
            assert!(unsafe {
                morton_encode_u32_var(pt.as_ptr(), 2, &mut mk as *mut u64 as *mut c_void)
            });
            assert_eq!(mk, lindel::morton_encode(pt));
            let mut dm = [0u32; 2];
            assert!(unsafe {
                perform_decode(
                    1,
                    32,
                    &mk as *const u64 as *const c_void,
                    dm.as_mut_ptr() as *mut c_void,
                    2,
                )
            });
            assert_eq!(dm, pt);
        }

        // 2D u64 Hilbert & Morton: boundaries + random samples
        let u64_edges = [
            0u64,
            1,
            0x0000_0000_FFFF_FFFF,
            0x0000_0001_0000_0000,
            0x5555_5555_5555_5555,
            0xAAAA_AAAA_AAAA_AAAA,
            0x7FFF_FFFF_FFFF_FFFF,
            0x8000_0000_0000_0000,
            u64::MAX,
        ];
        for &x in &u64_edges {
            for &y in &u64_edges {
                let pt = [x, y];
                let mut hk = 0u128;
                assert!(unsafe {
                    hilbert_encode_u64_var(pt.as_ptr(), 2, &mut hk as *mut u128 as *mut c_void)
                });
                assert_eq!(hk, lindel::hilbert_encode(pt));
                let mut dh = [0u64; 2];
                assert!(unsafe {
                    perform_decode(
                        0,
                        64,
                        &hk as *const u128 as *const c_void,
                        dh.as_mut_ptr() as *mut c_void,
                        2,
                    )
                });
                assert_eq!(dh, pt);

                let mut mk = 0u128;
                assert!(unsafe {
                    morton_encode_u64_var(pt.as_ptr(), 2, &mut mk as *mut u128 as *mut c_void)
                });
                assert_eq!(mk, lindel::morton_encode(pt));
                let mut dm = [0u64; 2];
                assert!(unsafe {
                    perform_decode(
                        1,
                        64,
                        &mk as *const u128 as *const c_void,
                        dm.as_mut_ptr() as *mut c_void,
                        2,
                    )
                });
                assert_eq!(dm, pt);
            }
        }
        for _ in 0..4096 {
            let pt = [next_u64(&mut rng), next_u64(&mut rng)];
            let mut hk = 0u128;
            assert!(unsafe {
                hilbert_encode_u64_var(pt.as_ptr(), 2, &mut hk as *mut u128 as *mut c_void)
            });
            assert_eq!(hk, lindel::hilbert_encode(pt));
            let mut dh = [0u64; 2];
            assert!(unsafe {
                perform_decode(
                    0,
                    64,
                    &hk as *const u128 as *const c_void,
                    dh.as_mut_ptr() as *mut c_void,
                    2,
                )
            });
            assert_eq!(dh, pt);

            let mut mk = 0u128;
            assert!(unsafe {
                morton_encode_u64_var(pt.as_ptr(), 2, &mut mk as *mut u128 as *mut c_void)
            });
            assert_eq!(mk, lindel::morton_encode(pt));
            let mut dm = [0u64; 2];
            assert!(unsafe {
                perform_decode(
                    1,
                    64,
                    &mk as *const u128 as *const c_void,
                    dm.as_mut_ptr() as *mut c_void,
                    2,
                )
            });
            assert_eq!(dm, pt);
        }
    }
}
