//! Vector similarity: the `spk:vector` literal datatype, a deterministic scoring kernel,
//! top-k search (`spk:vectorSearch`) and configured indexes with an HNSW graph.
//!
//! A vector is an ordinary RDF literal, `"[0.1, 0.2, 0.3]"^^<urn:x-sparkles:vector>`:
//! a JSON array of 1..=16384 finite numbers, each mapped to the nearest `f32`. A compact
//! form, `"zczMPc3MTD6amZk+"^^<urn:x-sparkles:vectorB64>`, holds the base64 of the
//! values as little-endian binary32. Both datatypes are vectors everywhere. The literal
//! stays authoritative (Sparkles never rewrites it).
//!
//! Search reads packed `f32` segments of a generation's base index. Without a
//! configuration they are packed per (predicate, dimension) on a predicate's first
//! search. A configured index (`vector.json`, see [`config`]) packs one predicate and
//! dimension in the background, adds an HNSW graph over the packed rows ([`hnsw`]), and
//! writes both to a file of the generation ([`persist`]). Every query overlays its
//! snapshot's inserted and deleted quads exactly, so each snapshot sees exactly its own
//! vectors whichever path answers it ([`search`]).

/// Datatype IRI of vector literals.
pub const DATATYPE: &str = "urn:x-sparkles:vector";
/// Datatype IRI of compact vector literals: the base64 (RFC 4648, with padding) of the
/// values as little-endian IEEE 754 binary32.
pub const DATATYPE_B64: &str = "urn:x-sparkles:vectorB64";

/// Whether `dt` is one of the two vector datatypes.
pub fn is_datatype(dt: &str) -> bool {
    dt == DATATYPE || dt == DATATYPE_B64
}

/// The vector of a literal of either vector datatype (`None` for another datatype).
pub fn parse_typed(lex: &str, dt: &str) -> Option<std::result::Result<Vec<f32>, String>> {
    match dt {
        DATATYPE => Some(parse(lex)),
        DATATYPE_B64 => Some(parse_b64(lex)),
        _ => None,
    }
}

/// Parse a compact vector's lexical form: base64 of 1..=16384 little-endian binary32
/// values, all finite. The error names the offset of the first problem.
pub fn parse_b64(lex: &str) -> std::result::Result<Vec<f32>, String> {
    if lex.len() > 1 << 20 {
        return Err("lexical form longer than 1 MiB".into());
    }
    let at =
        |i: usize, what: &str| format!("malformed spk:vectorB64 literal at offset {i}: {what}");
    let b = lex.as_bytes();
    if b.is_empty() || !b.len().is_multiple_of(4) {
        return Err(at(b.len(), "the length is not a positive multiple of 4"));
    }
    let val = |i: usize, c: u8| -> std::result::Result<u32, String> {
        Ok(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(at(i, "not a base64 character")),
        } as u32)
    };
    let mut bytes = Vec::with_capacity(b.len() / 4 * 3);
    for (q, chunk) in b.chunks(4).enumerate() {
        let i = q * 4;
        let last = i + 4 == b.len();
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return Err(at(i + 4 - pad, "misplaced '='"));
        }
        let mut n = 0u32;
        for (j, &c) in chunk[..4 - pad].iter().enumerate() {
            n |= val(i + j, c)? << (18 - 6 * j);
        }
        // the bits a padded group leaves over must be zero (a canonical encoding)
        if (pad == 1 && n & 0xff != 0) || (pad == 2 && n & 0xffff != 0) {
            return Err(at(i + 3 - pad, "non-zero padding bits"));
        }
        let three = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        bytes.extend_from_slice(&three[..3 - pad]);
    }
    if !bytes.len().is_multiple_of(4) {
        return Err(at(b.len(), "not a whole number of 4-byte values"));
    }
    let out: Vec<f32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    if out.len() > MAX_DIM {
        return Err(at(0, "more than 16384 elements"));
    }
    if let Some(i) = out.iter().position(|x| !x.is_finite()) {
        // value i starts at byte 4i, in the base64 group that begins at character 4i / 3 * 4
        return Err(at(i * 4 / 3 * 4, "a value that is not finite"));
    }
    Ok(out)
}

/// The compact lexical form of a vector (base64 of little-endian binary32).
pub fn canonical_b64(v: &[f32]) -> String {
    const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for j in 0..4 {
            if j <= c.len() {
                out.push(ALPHA[(n >> (18 - 6 * j) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}
/// Namespace of the vector functions and property function.
pub const NS: &str = "urn:x-sparkles:";
/// The top-k search property function.
pub const VECTOR_SEARCH: &str = "urn:x-sparkles:vectorSearch";
/// Largest dimension.
pub const MAX_DIM: usize = 16384;
/// Largest `k`.
pub const MAX_K: usize = 10_000;

static BUDGET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(4 << 30);

/// Memory the packed vectors of one generation may use (default 4 GiB).
pub fn budget() -> u64 {
    BUDGET.load(std::sync::atomic::Ordering::Relaxed)
}

/// Set the vector memory budget of this process.
pub fn set_budget(bytes: u64) {
    BUDGET.store(bytes, std::sync::atomic::Ordering::Relaxed);
}

/// Parse a vector's lexical form. The error names the byte offset of the first problem.
pub fn parse(lex: &str) -> std::result::Result<Vec<f32>, String> {
    if lex.len() > 1 << 20 {
        return Err("lexical form longer than 1 MiB".into());
    }
    let b = lex.as_bytes();
    let mut i = 0;
    let ws = |i: &mut usize| {
        while *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\n' | b'\r') {
            *i += 1;
        }
    };
    let at = |i: usize, what: &str| format!("malformed spk:vector literal at offset {i}: {what}");
    ws(&mut i);
    if b.get(i) != Some(&b'[') {
        return Err(at(i, "expected '['"));
    }
    i += 1;
    let mut out = Vec::new();
    loop {
        ws(&mut i);
        let start = i;
        // number = [ "-" ] ( "0" / [1-9] *DIGIT ) [ "." 1*DIGIT ] [ ("e"/"E") ["+"/"-"] 1*DIGIT ]
        if b.get(i) == Some(&b'-') {
            i += 1;
        }
        let digits = |i: &mut usize| {
            let s = *i;
            while *i < b.len() && b[*i].is_ascii_digit() {
                *i += 1;
            }
            *i - s
        };
        match b.get(i) {
            Some(b'0') => i += 1,
            Some(b'1'..=b'9') => {
                digits(&mut i);
            }
            _ => return Err(at(i, "expected a number")),
        }
        if b.get(i) == Some(&b'.') {
            i += 1;
            if digits(&mut i) == 0 {
                return Err(at(i, "expected a digit"));
            }
        }
        if matches!(b.get(i), Some(b'e' | b'E')) {
            i += 1;
            if matches!(b.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            if digits(&mut i) == 0 {
                return Err(at(i, "expected an exponent"));
            }
        }
        let x: f32 = lex[start..i]
            .parse()
            .map_err(|_| at(start, "not a number"))?;
        if !x.is_finite() {
            return Err(at(start, "out of the f32 range"));
        }
        out.push(x);
        if out.len() > MAX_DIM {
            return Err(at(start, "more than 16384 elements"));
        }
        ws(&mut i);
        match b.get(i) {
            Some(b',') => i += 1,
            Some(b']') => {
                i += 1;
                ws(&mut i);
                return if i == b.len() {
                    Ok(out)
                } else {
                    Err(at(i, "trailing characters"))
                };
            }
            _ => return Err(at(i, "expected ',' or ']'")),
        }
    }
}

/// Canonical lexical form (used only for literals Sparkles creates).
pub fn canonical(v: &[f32]) -> String {
    let parts: Vec<String> = v.iter().map(|x| format!("{x:?}")).collect();
    format!("[{}]", parts.join(","))
}

/// A vector literal in canonical form.
pub fn literal(v: &[f32]) -> oxrdf::Literal {
    oxrdf::Literal::new_typed_literal(canonical(v), oxrdf::NamedNode::new_unchecked(DATATYPE))
}

/// How search results are scored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Metric {
    /// cosine similarity (higher is better)
    Cosine,
    /// dot product (higher is better)
    Dot,
    /// L2 distance (lower is better)
    Euclidean,
}

impl Metric {
    pub fn parse(s: &str) -> Option<Metric> {
        Some(match s {
            "cosine" => Metric::Cosine,
            "dot" => Metric::Dot,
            "euclidean" => Metric::Euclidean,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            Metric::Cosine => "cosine",
            Metric::Dot => "dot",
            Metric::Euclidean => "euclidean",
        }
    }
    /// Whether larger scores are better.
    pub fn higher_is_better(self) -> bool {
        !matches!(self, Metric::Euclidean)
    }
}

/// Σ f(aᵢ, bᵢ) with eight independent accumulators summed in a fixed order: the result is
/// the same whether or not the loop is vectorized.
#[inline]
fn lanes(a: &[f32], b: &[f32], f: impl Fn(f32, f32) -> f32) -> f32 {
    let mut acc = [0f32; 8];
    let (ca, ra) = a.as_chunks::<8>();
    let (cb, rb) = b.as_chunks::<8>();
    for (x, y) in ca.iter().zip(cb) {
        for l in 0..8 {
            acc[l] += f(x[l], y[l]);
        }
    }
    for (l, (x, y)) in ra.iter().zip(rb).enumerate() {
        acc[l] += f(*x, *y);
    }
    ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7]))
}

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if a.len() == b.len() && a.len() >= 8 && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: runtime detection confirmed that the CPU supports `avx2`.
        return unsafe { exact_x86::dot(a, b) };
    }
    lanes(a, b, |x, y| x * y)
}

/// Squared Euclidean distance.
pub(crate) fn l2sq(a: &[f32], b: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if a.len() == b.len() && a.len() >= 8 && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: runtime detection confirmed that the CPU supports `avx2`.
        return unsafe { exact_x86::l2sq(a, b) };
    }
    lanes(a, b, |x, y| (x - y) * (x - y))
}

#[cfg(target_arch = "x86_64")]
mod exact_x86 {
    use bytemuck::must_cast;
    use std::arch::x86_64::*;

    /// Share each query load across four independent rows. Each accumulator
    /// still follows the single-row kernel's rounding and reduction order.
    #[target_feature(enable = "avx2")]
    pub fn four<const L2: bool>(query: &[f32], rows: [&[f32]; 4]) -> [f32; 4] {
        let (blocks, tail) = query.as_chunks::<8>();
        let parts = rows.map(|row| row.as_chunks::<8>());
        let mut acc = [_mm256_setzero_ps(); 4];
        for (i, block) in blocks.iter().enumerate() {
            let q: __m256 = must_cast(*block);
            for r in 0..4 {
                let v: __m256 = must_cast(parts[r].0[i]);
                let product = if L2 {
                    let d = _mm256_sub_ps(q, v);
                    _mm256_mul_ps(d, d)
                } else {
                    _mm256_mul_ps(q, v)
                };
                acc[r] = _mm256_add_ps(acc[r], product);
            }
        }
        std::array::from_fn(|r| {
            let mut out: [f32; 8] = must_cast(acc[r]);
            for (l, (&x, &y)) in tail.iter().zip(parts[r].1).enumerate() {
                out[l] += if L2 { (x - y) * (x - y) } else { x * y };
            }
            ((out[0] + out[4]) + (out[1] + out[5])) + ((out[2] + out[6]) + (out[3] + out[7]))
        })
    }

    /// Bit-identical 8-lane IEEE-754 dot product (no FMA contraction) over the length of
    /// the shorter operand.
    #[target_feature(enable = "avx2")]
    pub fn dot(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        let (ca, ra) = a[..n].as_chunks::<8>();
        let (cb, rb) = b[..n].as_chunks::<8>();
        let mut acc = _mm256_setzero_ps();
        for (x, y) in ca.iter().zip(cb) {
            acc = _mm256_add_ps(acc, _mm256_mul_ps(must_cast(*x), must_cast(*y)));
        }
        let mut out: [f32; 8] = must_cast(acc);
        for (l, (x, y)) in ra.iter().zip(rb).enumerate() {
            out[l] += *x * *y;
        }
        ((out[0] + out[4]) + (out[1] + out[5])) + ((out[2] + out[6]) + (out[3] + out[7]))
    }

    /// Bit-identical 8-lane IEEE-754 squared Euclidean distance (no FMA contraction) over
    /// the length of the shorter operand.
    #[target_feature(enable = "avx2")]
    pub fn l2sq(a: &[f32], b: &[f32]) -> f32 {
        let n = a.len().min(b.len());
        let (ca, ra) = a[..n].as_chunks::<8>();
        let (cb, rb) = b[..n].as_chunks::<8>();
        let mut acc = _mm256_setzero_ps();
        for (x, y) in ca.iter().zip(cb) {
            let d = _mm256_sub_ps(must_cast(*x), must_cast(*y));
            acc = _mm256_add_ps(acc, _mm256_mul_ps(d, d));
        }
        let mut out: [f32; 8] = must_cast(acc);
        for (l, (x, y)) in ra.iter().zip(rb).enumerate() {
            let d = *x - *y;
            out[l] += d * d;
        }
        ((out[0] + out[4]) + (out[1] + out[5])) + ((out[2] + out[6]) + (out[3] + out[7]))
    }
}

/// The distance the HNSW graph orders by (lower is nearer): `1 − cosine`, `−dot` or the
/// squared L2 distance. Rows a metric cannot score (a zero norm with cosine) are
/// infinitely far.
///
/// It sums with the faster [`fast`] kernels, whose rounding differs from [`dot`]'s. The
/// graph only chooses which rows to score, and every score comes from [`score`], so the
/// difference never reaches a result.
#[inline]
pub(crate) fn graph_dist(m: Metric, a: &[f32], a_norm: f32, b: &[f32], b_norm: f32) -> f32 {
    let d = match m {
        Metric::Cosine => {
            let n = a_norm * b_norm;
            if n == 0.0 {
                return f32::INFINITY;
            }
            1.0 - fast::dot(a, b) / n
        }
        Metric::Dot => -fast::dot(a, b),
        Metric::Euclidean => fast::l2sq(a, b),
    };
    if d.is_nan() { f32::INFINITY } else { d }
}

/// Hints to the CPU to load every cache line of `row` into L1. It does nothing on
/// processors other than x86-64.
#[inline]
pub(crate) fn prefetch_l1<T>(row: &[T]) {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        let p = row.as_ptr().cast::<i8>();
        for o in (0..std::mem::size_of_val(row)).step_by(64) {
            // SAFETY: SSE is part of the x86-64 baseline, `o` is below the size of `row`,
            // and a prefetch is a hint that never faults.
            unsafe { _mm_prefetch::<_MM_HINT_T0>(p.add(o)) };
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = row;
}

/// Dot products and squared distances for the HNSW graph, where only the order matters.
///
/// The [`dot`] that scores results keeps eight lanes summed in a fixed order, so a score
/// is the same on every machine, but its one addition chain per lane limits it to about
/// one addition every four cycles. These keep 32 independent lanes. On x86-64 CPUs with
/// AVX2 and FMA, detected at run time, they use fused multiply-adds over 256-bit
/// registers.
pub(crate) mod fast {
    /// Σ aᵢ·bᵢ.
    #[inline]
    pub fn dot(a: &[f32], b: &[f32]) -> f32 {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        {
            // SAFETY: runtime detection confirmed that the CPU supports `avx2` and `fma`.
            return unsafe { x86::dot(a, b) };
        }
        portable(a, b, |x, y| x * y)
    }

    /// Σ (aᵢ − bᵢ)².
    #[inline]
    pub fn l2sq(a: &[f32], b: &[f32]) -> f32 {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") && std::arch::is_x86_feature_detected!("fma")
        {
            // SAFETY: runtime detection confirmed the CPU supports `avx2` and `fma`.
            return unsafe { x86::l2sq(a, b) };
        }
        portable(a, b, |x, y| (x - y) * (x - y))
    }

    /// Whether the CPU computes over half-precision copies quickly ([`dot_f16`]): x86-64
    /// with F16C, AVX2 and FMA. Elsewhere the conversions would cost more than the
    /// memory they save, so graphs are built over the `f32` rows.
    pub fn f16_fast() -> bool {
        #[cfg(target_arch = "x86_64")]
        {
            std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma")
                && std::arch::is_x86_feature_detected!("f16c")
        }
        #[cfg(not(target_arch = "x86_64"))]
        false
    }

    /// `src` in IEEE 754 binary16, rounded to nearest, ties to even; values beyond the
    /// format's range become infinities.
    pub fn to_f16(src: &[f32], dst: &mut [u16]) {
        #[cfg(target_arch = "x86_64")]
        if f16_fast() {
            // SAFETY: `f16_fast()` confirmed that the CPU supports `avx2`, `fma` and `f16c`.
            return unsafe { x86::to_f16(src, dst) };
        }
        for (d, &x) in dst.iter_mut().zip(src) {
            *d = f16_of(x);
        }
    }

    /// Σ aᵢ·bᵢ over binary16 values ([`f16_fast`] CPUs only, else a slow loop).
    #[inline]
    pub fn dot_f16(a: &[u16], b: &[u16]) -> f32 {
        #[cfg(target_arch = "x86_64")]
        if f16_fast() {
            // SAFETY: `f16_fast()` confirmed the CPU supports `avx2`, `fma`, and `f16c`.
            return unsafe { x86::dot_f16(a, b) };
        }
        a.iter().zip(b).map(|(&x, &y)| f32_of(x) * f32_of(y)).sum()
    }

    /// Σ (aᵢ − bᵢ)² over binary16 values.
    #[inline]
    pub fn l2sq_f16(a: &[u16], b: &[u16]) -> f32 {
        #[cfg(target_arch = "x86_64")]
        if f16_fast() {
            // SAFETY: `f16_fast()` confirmed the CPU supports `avx2`, `fma`, and `f16c`.
            return unsafe { x86::l2sq_f16(a, b) };
        }
        a.iter()
            .zip(b)
            .map(|(&x, &y)| (f32_of(x) - f32_of(y)) * (f32_of(x) - f32_of(y)))
            .sum()
    }

    /// One `f32` in binary16, rounded to nearest, ties to even.
    pub fn f16_of(x: f32) -> u16 {
        let b = x.to_bits();
        let sign = ((b >> 16) & 0x8000) as u16;
        let exp = ((b >> 23) & 0xff) as i32;
        let man = b & 0x7f_ffff;
        if exp == 0xff {
            return sign | 0x7c00 | if man != 0 { 0x200 } else { 0 };
        }
        let e = exp - 127 + 15;
        if e >= 0x1f {
            return sign | 0x7c00;
        }
        // round the dropped bits of `m >> shift` to nearest, ties to even
        let round = |m: u32, shift: u32| -> u32 {
            let r = m >> shift;
            let rem = m & ((1 << shift) - 1);
            let half = 1 << (shift - 1);
            if rem > half || (rem == half && r & 1 == 1) {
                r + 1
            } else {
                r
            }
        };
        if e <= 0 {
            if e < -10 {
                return sign;
            }
            // a subnormal: the implicit bit joins the mantissa
            return sign | round(man | 0x80_0000, (14 - e) as u32) as u16;
        }
        // a carry out of the mantissa rounds into the exponent, up to infinity
        sign | round(((e as u32) << 23) | man, 13) as u16
    }

    /// One binary16 value as an `f32` (exact).
    pub fn f32_of(h: u16) -> f32 {
        let sign = ((h & 0x8000) as u32) << 16;
        let exp = ((h >> 10) & 0x1f) as u32;
        let man = (h & 0x3ff) as u32;
        let bits = match (exp, man) {
            (0, 0) => sign,
            (0, _) => {
                // a subnormal: shift the leading bit into the implicit place
                let lead = 31 - man.leading_zeros();
                sign | ((lead + 103) << 23) | ((man << (23 - lead)) & 0x7f_ffff)
            }
            (0x1f, _) => sign | 0x7f80_0000 | (man << 13),
            _ => sign | ((exp + 112) << 23) | (man << 13),
        };
        f32::from_bits(bits)
    }

    /// 32 independent lanes, which the compiler vectorizes for the baseline target.
    #[inline]
    pub(super) fn portable(a: &[f32], b: &[f32], f: impl Fn(f32, f32) -> f32) -> f32 {
        let mut acc = [0f32; 32];
        let (ca, ra) = a.as_chunks::<32>();
        let (cb, rb) = b.as_chunks::<32>();
        for (x, y) in ca.iter().zip(cb) {
            for l in 0..32 {
                acc[l] += f(x[l], y[l]);
            }
        }
        let mut s: f32 = acc.iter().sum();
        for (x, y) in ra.iter().zip(rb) {
            s += f(*x, *y);
        }
        s
    }

    #[cfg(target_arch = "x86_64")]
    mod x86 {
        use bytemuck::must_cast;
        use std::arch::x86_64::*;

        #[target_feature(enable = "avx2,fma")]
        fn hsum(v: __m256) -> f32 {
            let s = _mm_add_ps(_mm256_castps256_ps128(v), _mm256_extractf128_ps(v, 1));
            let s = _mm_add_ps(s, _mm_movehl_ps(s, s));
            let s = _mm_add_ss(s, _mm_shuffle_ps(s, s, 1));
            _mm_cvtss_f32(s)
        }

        /// The sum over 32 lanes of `step` (one fused update of 8 lanes), then the tail.
        #[target_feature(enable = "avx2,fma")]
        #[inline]
        fn run(
            a: &[f32],
            b: &[f32],
            step: impl Fn(__m256, __m256, __m256) -> __m256,
            tail: impl Fn(f32, f32) -> f32,
        ) -> f32 {
            let n = a.len().min(b.len());
            let (ca, ra) = a[..n].as_chunks::<8>();
            let (cb, rb) = b[..n].as_chunks::<8>();
            let (qa, ca) = ca.as_chunks::<4>();
            let (qb, cb) = cb.as_chunks::<4>();
            let load = |x: &[f32; 8]| -> __m256 { must_cast(*x) };
            let mut acc = [_mm256_setzero_ps(); 4];
            for (x, y) in qa.iter().zip(qb) {
                for k in 0..4 {
                    acc[k] = step(acc[k], load(&x[k]), load(&y[k]));
                }
            }
            for (x, y) in ca.iter().zip(cb) {
                acc[0] = step(acc[0], load(x), load(y));
            }
            let v = _mm256_add_ps(_mm256_add_ps(acc[0], acc[1]), _mm256_add_ps(acc[2], acc[3]));
            let mut s = hsum(v);
            for (&x, &y) in ra.iter().zip(rb) {
                s += tail(x, y);
            }
            s
        }

        #[target_feature(enable = "avx2,fma")]
        pub fn dot(a: &[f32], b: &[f32]) -> f32 {
            run(a, b, |c, x, y| _mm256_fmadd_ps(x, y, c), |x, y| x * y)
        }

        #[target_feature(enable = "avx2,fma")]
        pub fn l2sq(a: &[f32], b: &[f32]) -> f32 {
            run(
                a,
                b,
                |c, x, y| {
                    let d = _mm256_sub_ps(x, y);
                    _mm256_fmadd_ps(d, d, c)
                },
                |x, y| (x - y) * (x - y),
            )
        }

        #[target_feature(enable = "avx2,fma,f16c")]
        pub fn to_f16(src: &[f32], dst: &mut [u16]) {
            let n = src.len().min(dst.len());
            let (cs, rs) = src[..n].as_chunks::<8>();
            let (cd, rd) = dst[..n].as_chunks_mut::<8>();
            for (x, h) in cs.iter().zip(cd) {
                *h = must_cast(_mm256_cvtps_ph::<_MM_FROUND_TO_NEAREST_INT>(must_cast(*x)));
            }
            for (&x, h) in rs.iter().zip(rd) {
                *h = super::f16_of(x);
            }
        }

        /// The sum over 32 lanes of `step` over binary16 values widened to `f32`.
        #[target_feature(enable = "avx2,fma,f16c")]
        #[inline]
        fn run_f16(
            a: &[u16],
            b: &[u16],
            step: impl Fn(__m256, __m256, __m256) -> __m256,
            tail: impl Fn(f32, f32) -> f32,
        ) -> f32 {
            let n = a.len().min(b.len());
            let (ca, ra) = a[..n].as_chunks::<8>();
            let (cb, rb) = b[..n].as_chunks::<8>();
            let (qa, ca) = ca.as_chunks::<4>();
            let (qb, cb) = cb.as_chunks::<4>();
            let load = |x: &[u16; 8]| _mm256_cvtph_ps(must_cast(*x));
            let mut acc = [_mm256_setzero_ps(); 4];
            for (x, y) in qa.iter().zip(qb) {
                for k in 0..4 {
                    acc[k] = step(acc[k], load(&x[k]), load(&y[k]));
                }
            }
            for (x, y) in ca.iter().zip(cb) {
                acc[0] = step(acc[0], load(x), load(y));
            }
            let v = _mm256_add_ps(_mm256_add_ps(acc[0], acc[1]), _mm256_add_ps(acc[2], acc[3]));
            let mut s = hsum(v);
            for (&x, &y) in ra.iter().zip(rb) {
                s += tail(super::f32_of(x), super::f32_of(y));
            }
            s
        }

        #[target_feature(enable = "avx2,fma,f16c")]
        pub fn dot_f16(a: &[u16], b: &[u16]) -> f32 {
            run_f16(a, b, |c, x, y| _mm256_fmadd_ps(x, y, c), |x, y| x * y)
        }

        #[target_feature(enable = "avx2,fma,f16c")]
        pub fn l2sq_f16(a: &[u16], b: &[u16]) -> f32 {
            run_f16(
                a,
                b,
                |c, x, y| {
                    let d = _mm256_sub_ps(x, y);
                    _mm256_fmadd_ps(d, d, c)
                },
                |x, y| (x - y) * (x - y),
            )
        }
    }
}

/// Euclidean norm.
pub fn norm(a: &[f32]) -> f32 {
    dot(a, a).sqrt()
}

/// Score of `b` against `a` (`a_norm`, `b_norm`: their norms, used by cosine). `None`
/// when undefined: different dimensions, a zero norm with cosine, or a non-finite result.
pub fn score(m: Metric, a: &[f32], a_norm: f32, b: &[f32], b_norm: f32) -> Option<f32> {
    if a.len() != b.len() || (m == Metric::Cosine && (a_norm == 0.0 || b_norm == 0.0)) {
        return None;
    }
    let raw = if m == Metric::Euclidean {
        l2sq(a, b)
    } else {
        dot(a, b)
    };
    finish_score(m, raw, a_norm, b_norm)
}

fn finish_score(m: Metric, raw: f32, a_norm: f32, b_norm: f32) -> Option<f32> {
    let s = match m {
        Metric::Dot => raw,
        Metric::Euclidean => raw.sqrt(),
        Metric::Cosine => {
            if a_norm == 0.0 || b_norm == 0.0 {
                return None;
            }
            (raw / (a_norm * b_norm)).clamp(-1.0, 1.0)
        }
    };
    s.is_finite().then_some(s)
}

fn score_four(
    m: Metric,
    query: &[f32],
    qnorm: f32,
    rows: [&[f32]; 4],
    norms: [f32; 4],
) -> [Option<f32>; 4] {
    #[cfg(target_arch = "x86_64")]
    if query.len() >= 8
        && rows.iter().all(|row| row.len() == query.len())
        && std::arch::is_x86_feature_detected!("avx2")
    {
        // SAFETY: runtime detection confirmed that the CPU supports `avx2`.
        let raw = unsafe {
            if m == Metric::Euclidean {
                exact_x86::four::<true>(query, rows)
            } else {
                exact_x86::four::<false>(query, rows)
            }
        };
        return std::array::from_fn(|r| finish_score(m, raw[r], qnorm, norms[r]));
    }
    std::array::from_fn(|r| score(m, query, qnorm, rows[r], norms[r]))
}

/// The vector of a stored literal key (`"lex 0xFF ^urn:x-sparkles:vector`, or the
/// compact datatype), if it is a well-typed vector literal.
pub fn from_key(key: &[u8]) -> Option<Vec<f32>> {
    let rest = key.strip_prefix(b"\"")?;
    let sep = rest.iter().rposition(|&b| b == 0xFF)?;
    let dt = std::str::from_utf8(rest[sep + 1..].strip_prefix(b"^")?).ok()?;
    parse_typed(std::str::from_utf8(&rest[..sep]).ok()?, dt)?.ok()
}

/// Whether a stored key is a literal of one of the vector datatypes (well-typed or not).
pub fn is_vector_key(key: &[u8]) -> bool {
    key.first() == Some(&b'"')
        && (key.ends_with(DATATYPE.as_bytes()) || key.ends_with(DATATYPE_B64.as_bytes()))
}

pub(crate) mod bq;
pub mod cache;
pub mod config;
pub mod embed;
pub mod hnsw;
mod index;
pub mod live;
pub mod persist;
pub(crate) mod pq;
pub mod projection;
pub mod projection_file;
pub(crate) mod quant;
mod search;

pub use cache::{CacheStats, FilterSignature, VectorCacheKey, VectorResultCache};
pub use config::{
    HnswConfig, Quantization, SearchMode, VectorConfigFile, VectorIndexConfig, VectorIndexRequest,
    VectorIndexStatus,
};
pub(crate) use index::{BuildCtl, Carry, Outcome, build_index, first_dimension};
pub use index::{Built, GenerationVectors, PackedStatus, PredicateVectors, Segment, check_files};
pub use projection::{Projection, ProjectionConfig, ProjectionMethod};
pub use search::{Hit, Search, SearchInfo, search};
pub(crate) use search::{overlay_counts, search_with_admit};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grammar() {
        assert_eq!(parse("[1, 0.5,-2e1 ]").unwrap(), [1.0, 0.5, -20.0]);
        assert_eq!(parse(" [0] ").unwrap(), [0.0]);
        for bad in [
            "[]", "[NaN]", "[+1]", "[.5]", "[1.]", "[0x1]", "[[1]]", "[1,]", "1", "[1e39]", "[01]",
            "[1] x",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse("[1, x]").unwrap_err().contains("offset 4"));
        let v = [1.0f32, 0.1, 1e-7, -0.0];
        assert_eq!(parse(&canonical(&v)).unwrap(), v);
    }

    #[test]
    fn compact_grammar() {
        // 0.1, 0.2, 0.3 as little-endian binary32
        assert_eq!(parse_b64("zczMPc3MTD6amZk+").unwrap(), [0.1, 0.2, 0.3]);
        for v in [
            vec![1.0f32],
            vec![1.0, -2.5],
            vec![0.1, 1e-7, -0.0, 3.0e38],
            (0..300).map(|i| (i as f32).sin()).collect(),
        ] {
            let lex = canonical_b64(&v);
            assert_eq!(parse_b64(&lex).unwrap(), v, "{lex}");
            assert_eq!(parse_typed(&lex, DATATYPE_B64).unwrap().unwrap(), v);
        }
        // three bytes are not a value; NaN and infinity are not finite
        let nan = canonical_b64(&[f32::NAN]);
        for bad in [
            "",
            "AAA",
            "AAAA",
            "AAAAAAA=",
            "zczMPc3MTD6amZk",
            "zczM Pc3M",
            "zczMPc3MTD6amZk*",
            "A===",
            "AAAA=AAA",
            &nan,
            &canonical_b64(&[f32::INFINITY]),
        ] {
            assert!(parse_b64(bad).is_err(), "{bad:?}");
        }
        assert!(parse_b64("AAA=").is_err() && parse_b64("AB==").is_err());
        assert!(parse_typed("[1]", "http://example.org/x").is_none());
        let key = [
            b"\"".as_slice(),
            b"AACAPw==",
            &[0xFF],
            b"^",
            DATATYPE_B64.as_bytes(),
        ]
        .concat();
        assert_eq!(from_key(&key), Some(vec![1.0]));
        assert!(is_vector_key(&key));
    }

    #[test]
    fn kernel() {
        let a = [1.0, 2.0, 3.0];
        let b = [4.0, 5.0, 6.0];
        assert_eq!(dot(&a, &b), 32.0);
        assert_eq!(
            score(Metric::Euclidean, &[0.0, 0.0], 0.0, &[3.0, 4.0], 5.0),
            Some(5.0)
        );
        assert_eq!(score(Metric::Cosine, &a, norm(&a), &[0.0; 3], 0.0), None);
        assert_eq!(score(Metric::Dot, &a, 0.0, &[1.0, 2.0], 0.0), None);
        let long: Vec<f32> = (0..1000).map(|i| (i as f32).sin()).collect();
        let c = score(Metric::Cosine, &long, norm(&long), &long, norm(&long)).unwrap();
        assert!((c - 1.0).abs() < 1e-6);
        // bit-exact parity between runtime-dispatched AVX2 and portable 8-lane scalar
        for n in [0, 1, 7, 8, 9, 15, 16, 17, 31, 32, 33, 100, 384, 385, 1000] {
            let x: Vec<f32> = (0..n).map(|i| (i as f32 * 0.37).sin()).collect();
            let y: Vec<f32> = (0..n).map(|i| (i as f32 * 0.11).cos()).collect();
            assert_eq!(
                dot(&x, &y).to_bits(),
                lanes(&x, &y, |u, v| u * v).to_bits(),
                "dot bit-exact len={n}"
            );
            assert_eq!(
                l2sq(&x, &y).to_bits(),
                lanes(&x, &y, |u, v| (u - v) * (u - v)).to_bits(),
                "l2sq bit-exact len={n}"
            );
        }
    }

    /// The AVX2 scoring kernels are safe functions, so an operand shorter than the other
    /// must bound the loads, and every element below its length must meet its own partner.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn exact_kernels_stop_at_the_shorter_operand() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        for (n, m) in [
            (0, 24),
            (8, 24),
            (16, 24),
            (9, 24),
            (9, 17),
            (7, 9),
            (15, 23),
        ] {
            let short: Vec<f32> = (0..n).map(|i| (i as f32 * 0.11).cos()).collect();
            let long: Vec<f32> = (0..m).map(|i| (i as f32 * 0.37).sin()).collect();
            // SAFETY: runtime detection confirmed that the CPU supports `avx2`.
            let got = unsafe {
                [
                    exact_x86::dot(&long, &short),
                    exact_x86::dot(&short, &long),
                    exact_x86::l2sq(&long, &short),
                    exact_x86::l2sq(&short, &long),
                ]
            };
            let (d, l) = (dot(&long[..n], &short), l2sq(&long[..n], &short));
            assert_eq!(
                got.map(f32::to_bits),
                [d, d, l, l].map(f32::to_bits),
                "{n} and {m}"
            );
        }
    }

    #[test]
    fn four_rows_match_single_row_bits() {
        for n in [0, 1, 7, 8, 9, 15, 32, 33, 127, 384, 385, 1536] {
            let x: Vec<_> = (0..n).map(|i| (i as f32 * 0.37).sin()).collect();
            let y: Vec<_> = (0..n).map(|i| (i as f32 * 0.11).cos()).collect();
            let zeros = vec![0.0; n];
            let huge = vec![f32::MAX; n];
            let rows = [x.as_slice(), &y, &zeros, &huge];
            let norms = rows.map(norm);
            for m in [Metric::Dot, Metric::Cosine, Metric::Euclidean] {
                for q in rows {
                    let got = score_four(m, q, norm(q), rows, norms);
                    for i in 0..4 {
                        let want = score(m, q, norm(q), rows[i], norms[i]);
                        assert_eq!(got[i].map(f32::to_bits), want.map(f32::to_bits));
                    }
                }
            }
        }
    }

    /// The graph's kernels agree with the scoring ones up to rounding, at every length
    /// around the vector widths.
    #[test]
    fn graph_kernels() {
        for n in [0, 1, 7, 8, 9, 31, 32, 33, 63, 64, 100, 384, 385] {
            let a: Vec<f32> = (0..n).map(|i| (i as f32 * 0.37).sin()).collect();
            let b: Vec<f32> = (0..n).map(|i| (i as f32 * 0.11).cos()).collect();
            let close = |x: f32, y: f32| (x - y).abs() <= 1e-4 * (1.0 + y.abs());
            assert!(close(fast::dot(&a, &b), dot(&a, &b)), "dot {n}");
            assert!(close(fast::l2sq(&a, &b), l2sq(&a, &b)), "l2sq {n}");
            let p = fast::portable(&a, &b, |x, y| x * y);
            assert!(close(p, dot(&a, &b)), "portable {n}");
            let (mut ha, mut hb) = (vec![0u16; n], vec![0u16; n]);
            fast::to_f16(&a, &mut ha);
            fast::to_f16(&b, &mut hb);
            let near = |x: f32, y: f32| (x - y).abs() <= 2e-3 * (1.0 + y.abs());
            assert!(near(fast::dot_f16(&ha, &hb), dot(&a, &b)), "dot_f16 {n}");
            assert!(near(fast::l2sq_f16(&ha, &hb), l2sq(&a, &b)), "l2sq_f16 {n}");
        }
    }

    /// The binary16 conversions round to nearest, ties to even, and agree with the
    /// hardware's (where it has them) on normal, subnormal, tied and huge values.
    #[test]
    fn f16_conversions() {
        let mut vals: Vec<f32> = vec![
            0.0,
            -0.0,
            1.0,
            -1.0,
            0.5,
            65504.0,
            65520.0,
            1e6,
            -1e6,
            6.1e-5,
            5.96e-8,
            2.9e-8,
            3e-8,
            1e-9,
            1.0 + 1.0 / 2048.0,
            1.0 + 3.0 / 2048.0,
            f32::INFINITY,
        ];
        let mut z = 1u64;
        for _ in 0..20_000 {
            z = z
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let x = f32::from_bits((z >> 32) as u32);
            if x.is_finite() {
                vals.push(x);
            }
        }
        let mut hw = vec![0u16; vals.len()];
        fast::to_f16(&vals, &mut hw);
        for (i, &x) in vals.iter().enumerate() {
            let h = fast::f16_of(x);
            assert_eq!(h, hw[i], "{x:e}");
            let back = fast::f32_of(h);
            if x.abs() < 65504.0 {
                // within half a unit in the last place: 2⁻¹¹ relative for normal
                // values, 2⁻²⁵ absolute for subnormal ones
                let tol = (x.abs() / 2048.0).max(1.0 / (1u64 << 25) as f32);
                assert!((back - x).abs() <= tol, "{x:e} -> {back:e}");
            }
        }
        // every binary16 value converts back to itself
        for h in 0..=u16::MAX {
            let x = fast::f32_of(h);
            if !x.is_nan() {
                assert_eq!(fast::f16_of(x), h, "{h:#x}");
            }
        }
        assert_eq!(fast::f16_of(1.0 + 1.0 / 2048.0), 0x3c00); // a tie rounds to even
        assert_eq!(fast::f16_of(1.0 + 3.0 / 2048.0), 0x3c02);
        assert_eq!(fast::f16_of(65520.0), 0x7c00);
    }
}
