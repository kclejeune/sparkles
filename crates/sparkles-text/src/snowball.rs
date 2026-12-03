//! Snowball 2.0.0 stemmers ported from Lucene 9.11.1 (`org.tartarus.snowball.ext.*`,
//! BSD-3-Clause / Apache-2.0) for the `jena-text` languages not in `rust-stemmers`:
//! Armenian, Basque, Catalan, and Irish.
#![allow(
    dead_code,
    non_snake_case,
    unused_mut,
    unused_labels,
    unused_assignments,
    clippy::all
)]

struct Among {
    s: &'static [u16],
    substring_i: i32,
    result: i32,
}

struct Env {
    current: Vec<u16>,
    cursor: usize,
    limit: usize,
    limit_backward: usize,
    bra: usize,
    ket: usize,
}

impl Env {
    fn new(word: &str) -> Self {
        let current: Vec<u16> = word.encode_utf16().collect();
        let limit = current.len();
        Self {
            current,
            cursor: 0,
            limit,
            limit_backward: 0,
            bra: 0,
            ket: limit,
        }
    }

    fn into_string(self) -> String {
        String::from_utf16_lossy(&self.current[..self.limit])
    }

    fn in_grouping(&mut self, s: &[u8], min: u32, max: u32) -> bool {
        if self.cursor >= self.limit {
            return false;
        }
        let ch = self.current[self.cursor] as u32;
        if ch > max || ch < min {
            return false;
        }
        let off = (ch - min) as usize;
        if (s[off >> 3] & (1u8 << (off & 7))) == 0 {
            return false;
        }
        self.cursor += 1;
        true
    }

    fn out_grouping(&mut self, s: &[u8], min: u32, max: u32) -> bool {
        if self.cursor >= self.limit {
            return false;
        }
        let ch = self.current[self.cursor] as u32;
        if ch > max || ch < min {
            self.cursor += 1;
            return true;
        }
        let off = (ch - min) as usize;
        if (s[off >> 3] & (1u8 << (off & 7))) == 0 {
            self.cursor += 1;
            return true;
        }
        false
    }

    fn find_among(&mut self, v: &[Among]) -> i32 {
        let mut i: usize = 0;
        let mut j: usize = v.len();
        let c = self.cursor;
        let l = self.limit;
        let mut common_i = 0usize;
        let mut common_j = 0usize;
        let mut first_key_inspected = false;

        loop {
            let k = i + ((j - i) >> 1);
            let mut diff: i32 = 0;
            let mut common = common_i.min(common_j);
            let w = &v[k];
            for &ch in &w.s[common..] {
                if c + common == l {
                    diff = -1;
                    break;
                }
                diff = self.current[c + common] as i32 - ch as i32;
                if diff != 0 {
                    break;
                }
                common += 1;
            }
            if diff < 0 {
                j = k;
                common_j = common;
            } else {
                i = k;
                common_i = common;
            }
            if j - i <= 1 {
                if i > 0 || j == i || first_key_inspected {
                    break;
                }
                first_key_inspected = true;
            }
        }
        let mut idx = i as i32;
        loop {
            let w = &v[idx as usize];
            if common_i >= w.s.len() {
                self.cursor = c + w.s.len();
                return w.result;
            }
            idx = w.substring_i;
            if idx < 0 {
                return 0;
            }
        }
    }

    fn find_among_b(&mut self, v: &[Among]) -> i32 {
        let mut i: usize = 0;
        let mut j: usize = v.len();
        let c = self.cursor;
        let lb = self.limit_backward;
        let mut common_i = 0usize;
        let mut common_j = 0usize;
        let mut first_key_inspected = false;

        loop {
            let k = i + ((j - i) >> 1);
            let mut diff: i32 = 0;
            let mut common = common_i.min(common_j);
            let w = &v[k];
            let mut i2 = w.s.len() as isize - 1 - common as isize;
            while i2 >= 0 {
                if c - common == lb {
                    diff = -1;
                    break;
                }
                diff = self.current[c - 1 - common] as i32 - w.s[i2 as usize] as i32;
                if diff != 0 {
                    break;
                }
                common += 1;
                i2 -= 1;
            }
            if diff < 0 {
                j = k;
                common_j = common;
            } else {
                i = k;
                common_i = common;
            }
            if j - i <= 1 {
                if i > 0 || j == i || first_key_inspected {
                    break;
                }
                first_key_inspected = true;
            }
        }
        let mut idx = i as i32;
        loop {
            let w = &v[idx as usize];
            if common_i >= w.s.len() {
                self.cursor = c - w.s.len();
                return w.result;
            }
            idx = w.substring_i;
            if idx < 0 {
                return 0;
            }
        }
    }

    fn slice_from(&mut self, s: &str) {
        let rep: Vec<u16> = s.encode_utf16().collect();
        let old_len = self.ket - self.bra;
        let new_len = rep.len();
        self.current.splice(self.bra..self.ket, rep);
        self.limit = self.limit + new_len - old_len;
        if self.cursor >= self.ket {
            self.cursor = self.cursor + new_len - old_len;
        } else if self.cursor > self.bra {
            self.cursor = self.bra;
        }
    }

    fn slice_del(&mut self) {
        self.slice_from("");
    }
}

pub fn armenian(word: &str) -> Option<String> {
    Some(armenian::stem(word))
}

pub fn basque(word: &str) -> Option<String> {
    Some(basque::stem(word))
}

pub fn catalan(word: &str) -> Option<String> {
    Some(catalan::stem(word))
}

pub fn irish(word: &str) -> Option<String> {
    Some(irish::stem(word))
}

mod armenian {
    use super::{Among, Env};

    const A_0: &[Among] = &[
        Among {
            s: &[0x0580, 0x0578, 0x0580, 0x0564],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0580, 0x0578, 0x0580, 0x0564],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x056C, 0x056B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x056F, 0x056B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0580, 0x0561, 0x056F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0572],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x056F, 0x0561, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0580, 0x0561, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x056F, 0x0565, 0x0576],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0580, 0x0565, 0x0576],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0580, 0x0567, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x056B, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0563, 0x056B, 0x0576],
            substring_i: 12,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x057E, 0x056B, 0x0576],
            substring_i: 12,
            result: 1,
        },
        Among {
            s: &[0x056C, 0x0561, 0x0575, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0578, 0x0582, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057A, 0x0565, 0x057D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x056B, 0x057E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x057F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x057E, 0x0565, 0x057F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x056F, 0x0578, 0x057F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0562, 0x0561, 0x0580],
            substring_i: -1,
            result: 1,
        },
    ];

    const A_1: &[Among] = &[
        Among {
            s: &[0x0561],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0561],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0581, 0x0561],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0565],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0580, 0x056B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x056B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0581, 0x056B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0565, 0x0581, 0x056B],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x056C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0568, 0x0561, 0x056C],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576, 0x0561, 0x056C],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0576, 0x0561, 0x056C],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0576, 0x0561, 0x056C],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x056C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0568, 0x0565, 0x056C],
            substring_i: 13,
            result: 1,
        },
        Among {
            s: &[0x0576, 0x0565, 0x056C],
            substring_i: 13,
            result: 1,
        },
        Among {
            s: &[0x0581, 0x0576, 0x0565, 0x056C],
            substring_i: 15,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0581, 0x0576, 0x0565, 0x056C],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x0579, 0x0565, 0x056C],
            substring_i: 13,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0565, 0x056C],
            substring_i: 13,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x057E, 0x0565, 0x056C],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0581, 0x057E, 0x0565, 0x056C],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x057F, 0x0565, 0x056C],
            substring_i: 13,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x057F, 0x0565, 0x056C],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x057F, 0x0565, 0x056C],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[0x056F, 0x0578, 0x057F, 0x0565, 0x056C],
            substring_i: 24,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0561, 0x056E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0574],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0578, 0x0582, 0x0574],
            substring_i: 27,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0581, 0x0561, 0x0576],
            substring_i: 29,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0561, 0x0576],
            substring_i: 30,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0580, 0x056B, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x056B, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0581, 0x056B, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0565, 0x0581, 0x056B, 0x0576],
            substring_i: 34,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x056C, 0x056B, 0x057D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x056C, 0x056B, 0x057D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x057E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0561, 0x057E],
            substring_i: 38,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0581, 0x0561, 0x057E],
            substring_i: 38,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x056C, 0x0578, 0x057E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x056C, 0x0578, 0x057E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0580],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0561, 0x0580],
            substring_i: 43,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0581, 0x0561, 0x0580],
            substring_i: 43,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0580, 0x056B, 0x0580],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x056B, 0x0580],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0581, 0x056B, 0x0580],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0565, 0x0581, 0x056B, 0x0580],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0581],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0580, 0x0565, 0x0581],
            substring_i: 51,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x056C, 0x0578, 0x0582, 0x0581],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x056C, 0x0578, 0x0582, 0x0581],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x056C, 0x0578, 0x0582],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x056C, 0x0578, 0x0582],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0584],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0581, 0x0561, 0x0584],
            substring_i: 57,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0561, 0x0584],
            substring_i: 58,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0580, 0x056B, 0x0584],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x056B, 0x0584],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0581, 0x056B, 0x0584],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0565, 0x0581, 0x056B, 0x0584],
            substring_i: 62,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576, 0x0584],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0581, 0x0561, 0x0576, 0x0584],
            substring_i: 64,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0561, 0x0576, 0x0584],
            substring_i: 65,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x0580, 0x056B, 0x0576, 0x0584],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0581, 0x056B, 0x0576, 0x0584],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0581, 0x056B, 0x0576, 0x0584],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0565, 0x0581, 0x056B, 0x0576, 0x0584],
            substring_i: 69,
            result: 1,
        },
    ];

    const A_2: &[Among] = &[
        Among {
            s: &[0x0578, 0x0580, 0x0564],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0575, 0x0569],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0570, 0x056B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0581, 0x056B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x056B, 0x056C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x056F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0575, 0x0561, 0x056F],
            substring_i: 5,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576, 0x0561, 0x056F],
            substring_i: 5,
            result: 1,
        },
        Among {
            s: &[0x056B, 0x056F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x056F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057A, 0x0561, 0x0576],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x057D, 0x057F, 0x0561, 0x0576],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0580, 0x0561, 0x0576],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0572, 0x0567, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0575, 0x0578, 0x0582, 0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0569, 0x0575, 0x0578, 0x0582, 0x0576],
            substring_i: 15,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x056E, 0x0578],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x056B, 0x0579],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x057D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x057D, 0x057F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0563, 0x0561, 0x0580],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0578, 0x0580],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x057E, 0x0578, 0x0580],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0581],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576, 0x0585, 0x0581],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0584],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0579, 0x0565, 0x0584],
            substring_i: 27,
            result: 1,
        },
        Among {
            s: &[0x056B, 0x0584],
            substring_i: 27,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x056C, 0x056B, 0x0584],
            substring_i: 29,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576, 0x056B, 0x0584],
            substring_i: 29,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0561, 0x056E, 0x0584],
            substring_i: 27,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0575, 0x0584],
            substring_i: 27,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0576, 0x0584],
            substring_i: 27,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0576, 0x0584],
            substring_i: 27,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0576, 0x0584],
            substring_i: 27,
            result: 1,
        },
        Among {
            s: &[0x0574, 0x0578, 0x0582, 0x0576, 0x0584],
            substring_i: 36,
            result: 1,
        },
        Among {
            s: &[0x056B, 0x0579, 0x0584],
            substring_i: 27,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0580, 0x0584],
            substring_i: 27,
            result: 1,
        },
    ];

    const A_3: &[Among] = &[
        Among {
            s: &[0x057D, 0x0561],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0561],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0574, 0x0562],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0564],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576, 0x0564],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0569, 0x0575, 0x0561, 0x0576, 0x0564],
            substring_i: 4,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0561, 0x0576, 0x0564],
            substring_i: 4,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x057B, 0x0564],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0580, 0x0564],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x0576, 0x0565, 0x0580, 0x0564],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0564],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x0568],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576, 0x0568],
            substring_i: 11,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0569, 0x0575, 0x0561, 0x0576, 0x0568],
            substring_i: 12,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0561, 0x0576, 0x0568],
            substring_i: 12,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x057B, 0x0568],
            substring_i: 11,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0580, 0x0568],
            substring_i: 11,
            result: 1,
        },
        Among {
            s: &[0x0576, 0x0565, 0x0580, 0x0568],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x056B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x056B],
            substring_i: 18,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0580, 0x056B],
            substring_i: 18,
            result: 1,
        },
        Among {
            s: &[0x0576, 0x0565, 0x0580, 0x056B],
            substring_i: 20,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576, 0x0578, 0x0582, 0x0574],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0580, 0x0578, 0x0582, 0x0574],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0576, 0x0565, 0x0580, 0x0578, 0x0582, 0x0574],
            substring_i: 23,
            result: 1,
        },
        Among {
            s: &[0x0576],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576],
            substring_i: 25,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0569, 0x0575, 0x0561, 0x0576],
            substring_i: 26,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0561, 0x0576],
            substring_i: 26,
            result: 1,
        },
        Among {
            s: &[0x056B, 0x0576],
            substring_i: 25,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0580, 0x056B, 0x0576],
            substring_i: 29,
            result: 1,
        },
        Among {
            s: &[0x0576, 0x0565, 0x0580, 0x056B, 0x0576],
            substring_i: 30,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0569, 0x0575, 0x0561, 0x0576, 0x0576],
            substring_i: 25,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0580, 0x0576],
            substring_i: 25,
            result: 1,
        },
        Among {
            s: &[0x0576, 0x0565, 0x0580, 0x0576],
            substring_i: 33,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0576],
            substring_i: 25,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x057B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0569, 0x0575, 0x0561, 0x0576, 0x057D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0561, 0x0576, 0x057D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x057B, 0x057D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x057E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0561, 0x0576, 0x0578, 0x057E],
            substring_i: 40,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0578, 0x057E],
            substring_i: 40,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0580, 0x0578, 0x057E],
            substring_i: 40,
            result: 1,
        },
        Among {
            s: &[0x0576, 0x0565, 0x0580, 0x0578, 0x057E],
            substring_i: 43,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0580],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0576, 0x0565, 0x0580],
            substring_i: 45,
            result: 1,
        },
        Among {
            s: &[0x0581],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x056B, 0x0581],
            substring_i: 47,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x0561, 0x0576, 0x056B, 0x0581],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x057B, 0x056B, 0x0581],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[0x057E, 0x056B, 0x0581],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[0x0565, 0x0580, 0x056B, 0x0581],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[0x0576, 0x0565, 0x0580, 0x056B, 0x0581],
            substring_i: 52,
            result: 1,
        },
        Among {
            s: &[0x0581, 0x056B, 0x0581],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0581],
            substring_i: 47,
            result: 1,
        },
        Among {
            s: &[0x0578, 0x0582, 0x0581],
            substring_i: 47,
            result: 1,
        },
    ];

    const G_V: &[u8] = &[209, 4, 128, 0, 18];

    struct State {
        env: Env,
        i_p2: usize,
        i_pv: usize,
    }

    impl State {
        fn r_mark_regions(&mut self) -> bool {
            self.i_pv = self.env.limit;
            self.i_p2 = self.env.limit;
            let mut v_1 = self.env.cursor;
            'lab0: {
                'golab1: loop {
                    'lab2: {
                        if !(self.env.in_grouping(G_V, 1377, 1413)) {
                            break 'lab2;
                        }
                        break 'golab1;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab0;
                    }
                    self.env.cursor += 1;
                }
                self.i_pv = self.env.cursor;
                'golab3: loop {
                    'lab4: {
                        if !(self.env.out_grouping(G_V, 1377, 1413)) {
                            break 'lab4;
                        }
                        break 'golab3;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab0;
                    }
                    self.env.cursor += 1;
                }
                'golab5: loop {
                    'lab6: {
                        if !(self.env.in_grouping(G_V, 1377, 1413)) {
                            break 'lab6;
                        }
                        break 'golab5;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab0;
                    }
                    self.env.cursor += 1;
                }
                'golab7: loop {
                    'lab8: {
                        if !(self.env.out_grouping(G_V, 1377, 1413)) {
                            break 'lab8;
                        }
                        break 'golab7;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab0;
                    }
                    self.env.cursor += 1;
                }
                self.i_p2 = self.env.cursor;
            }
            self.env.cursor = v_1;
            return true;
        }

        fn r_R2(&mut self) -> bool {
            if !(self.i_p2 <= self.env.cursor) {
                return false;
            }
            return true;
        }

        fn r_adjective(&mut self) -> bool {
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_0) == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.slice_del();
            return true;
        }

        fn r_verb(&mut self) -> bool {
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_1) == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.slice_del();
            return true;
        }

        fn r_noun(&mut self) -> bool {
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_2) == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.slice_del();
            return true;
        }

        fn r_ending(&mut self) -> bool {
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_3) == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R2() {
                return false;
            }
            self.env.slice_del();
            return true;
        }

        fn stem(&mut self) -> bool {
            self.r_mark_regions();
            self.env.limit_backward = self.env.cursor;
            self.env.cursor = self.env.limit;
            if self.env.cursor < self.i_pv {
                return false;
            }
            let mut v_3 = self.env.limit_backward;
            self.env.limit_backward = self.i_pv;
            let mut v_4 = self.env.limit - self.env.cursor;
            self.r_ending();
            self.env.cursor = self.env.limit - v_4;
            let mut v_5 = self.env.limit - self.env.cursor;
            self.r_verb();
            self.env.cursor = self.env.limit - v_5;
            let mut v_6 = self.env.limit - self.env.cursor;
            self.r_adjective();
            self.env.cursor = self.env.limit - v_6;
            let mut v_7 = self.env.limit - self.env.cursor;
            self.r_noun();
            self.env.cursor = self.env.limit - v_7;
            self.env.limit_backward = v_3;
            self.env.cursor = self.env.limit_backward;
            return true;
        }
    }

    pub(super) fn stem(word: &str) -> String {
        let mut st = State {
            env: Env::new(word),
            i_p2: 0,
            i_pv: 0,
        };
        st.stem();
        st.env.into_string()
    }
}

mod basque {
    use super::{Among, Env};

    const A_0: &[Among] = &[
        Among {
            s: &[105, 100, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[98, 105, 100, 101, 97],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[107, 105, 100, 101, 97],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[112, 105, 100, 101, 97],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[107, 117, 110, 100, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 97, 108, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 105, 108, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 105, 108, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 117, 110, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 117, 110, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 103, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 97, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 108, 100, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 108, 100, 105, 97],
            substring_i: 12,
            result: 1,
        },
        Among {
            s: &[107, 97, 114, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 97, 114, 114, 105, 97],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[107, 97, 114, 114, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 107, 97],
            substring_i: 17,
            result: 1,
        },
        Among {
            s: &[108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[109, 101, 110, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[112, 101, 110, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 105, 110, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 122, 105, 110, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 101, 122, 105, 110, 97],
            substring_i: 23,
            result: 1,
        },
        Among {
            s: &[107, 117, 110, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 117, 110, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 105, 122, 117, 110, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[98, 101, 114, 97],
            substring_i: 28,
            result: 1,
        },
        Among {
            s: &[97, 114, 97, 98, 101, 114, 97],
            substring_i: 29,
            result: 4,
        },
        Among {
            s: &[107, 101, 114, 97],
            substring_i: 28,
            result: 1,
        },
        Among {
            s: &[112, 101, 114, 97],
            substring_i: 28,
            result: 1,
        },
        Among {
            s: &[111, 114, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 111, 114, 114, 97],
            substring_i: 33,
            result: 1,
        },
        Among {
            s: &[100, 117, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 117, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 117, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 117, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 116, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 101, 116, 97],
            substring_i: 39,
            result: 1,
        },
        Among {
            s: &[103, 97, 105, 108, 117, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 122, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 114, 101, 122, 97],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[116, 122, 97],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[103, 97, 105, 116, 122, 97],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[107, 97, 105, 116, 122, 97],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[107, 117, 110, 116, 122, 97],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[105, 100, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[98, 105, 100, 101],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[107, 105, 100, 101],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[112, 105, 100, 101],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[107, 117, 110, 100, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 107, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 101, 107, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[108, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 97, 108, 101],
            substring_i: 55,
            result: 1,
        },
        Among {
            s: &[116, 97, 105, 108, 101],
            substring_i: 55,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 105, 108, 101],
            substring_i: 55,
            result: 1,
        },
        Among {
            s: &[103, 117, 110, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 117, 110, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 116, 122, 101],
            substring_i: 61,
            result: 1,
        },
        Among {
            s: &[103, 97, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 108, 100, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 108, 100, 105],
            substring_i: 64,
            result: 1,
        },
        Among {
            s: &[107, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 114, 105],
            substring_i: 67,
            result: 1,
        },
        Among {
            s: &[108, 97, 114, 105],
            substring_i: 67,
            result: 1,
        },
        Among {
            s: &[116, 97, 114, 105],
            substring_i: 67,
            result: 1,
        },
        Among {
            s: &[101, 116, 97, 114, 105],
            substring_i: 70,
            result: 1,
        },
        Among {
            s: &[103, 97, 114, 114, 105],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[107, 97, 114, 114, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 97, 122, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 114, 97, 122, 105],
            substring_i: 74,
            result: 1,
        },
        Among {
            s: &[97, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 97, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[114, 101, 97, 110],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[107, 97, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[101, 116, 97, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[97, 116, 115, 101, 100, 101, 110],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[109, 101, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[112, 101, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 105, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[114, 101, 107, 105, 110],
            substring_i: 84,
            result: 1,
        },
        Among {
            s: &[101, 122, 105, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 101, 122, 105, 110],
            substring_i: 86,
            result: 1,
        },
        Among {
            s: &[116, 117, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 105, 122, 117, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 103, 111],
            substring_i: 90,
            result: 1,
        },
        Among {
            s: &[116, 105, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 97, 107, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 114],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 111, 114],
            substring_i: 94,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 97, 105, 108, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 116, 117],
            substring_i: 99,
            result: 1,
        },
        Among {
            s: &[97, 108, 100, 97, 116, 117],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[116, 97, 116, 117],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[98, 97, 100, 105, 116, 117],
            substring_i: 99,
            result: 5,
        },
        Among {
            s: &[101, 122],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 114, 101, 122],
            substring_i: 104,
            result: 1,
        },
        Among {
            s: &[116, 122, 101, 122],
            substring_i: 104,
            result: 1,
        },
        Among {
            s: &[103, 97, 105, 116, 122],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 105, 116, 122],
            substring_i: -1,
            result: 1,
        },
    ];

    const A_1: &[Among] = &[
        Among {
            s: &[97, 100, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 100, 97],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[97, 110, 100, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 101, 110, 100, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 97, 98, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 98, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 108, 100, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 108, 100, 101, 97],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[116, 97, 108, 100, 101, 97],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[111, 114, 100, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[122, 97, 108, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 108, 101, 97],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[103, 105, 108, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 109, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 117, 109, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[110, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 110, 101, 97],
            substring_i: 15,
            result: 1,
        },
        Among {
            s: &[122, 105, 111, 110, 101, 97],
            substring_i: 15,
            result: 1,
        },
        Among {
            s: &[117, 110, 101, 97],
            substring_i: 15,
            result: 1,
        },
        Among {
            s: &[103, 117, 110, 101, 97],
            substring_i: 18,
            result: 1,
        },
        Among {
            s: &[112, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 117, 114, 114, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 111, 116, 101, 97],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[97, 114, 116, 101, 97],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[111, 115, 116, 101, 97],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[101, 116, 120, 101, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 110, 103, 97],
            substring_i: 27,
            result: 1,
        },
        Among {
            s: &[103, 97, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 108, 100, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 108, 100, 105, 97],
            substring_i: 30,
            result: 1,
        },
        Among {
            s: &[104, 97, 110, 100, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[109, 101, 110, 100, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 101, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 103, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 101, 103, 105, 97],
            substring_i: 35,
            result: 1,
        },
        Among {
            s: &[116, 101, 103, 105, 97],
            substring_i: 35,
            result: 1,
        },
        Among {
            s: &[110, 97, 104, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 104, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 111, 107, 105, 97],
            substring_i: 40,
            result: 1,
        },
        Among {
            s: &[111, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 111, 105, 97],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[97, 114, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 114, 105, 97],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[108, 97, 114, 105, 97],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[116, 97, 114, 105, 97],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[101, 114, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 101, 114, 105, 97],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[116, 101, 114, 105, 97],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[103, 97, 114, 114, 105, 97],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[108, 97, 114, 114, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 105, 114, 114, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 117, 114, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 115, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 122, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[98, 105, 122, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 110, 116, 122, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[106, 111, 107, 97],
            substring_i: 60,
            result: 3,
        },
        Among {
            s: &[97, 117, 114, 107, 97],
            substring_i: 60,
            result: 10,
        },
        Among {
            s: &[115, 107, 97],
            substring_i: 60,
            result: 1,
        },
        Among {
            s: &[120, 107, 97],
            substring_i: 60,
            result: 1,
        },
        Among {
            s: &[122, 107, 97],
            substring_i: 60,
            result: 1,
        },
        Among {
            s: &[103, 105, 98, 101, 108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 101, 108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 105, 108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[115, 107, 105, 108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 105, 108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[110, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 110, 97],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[101, 110, 97],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[103, 97, 114, 114, 101, 110, 97],
            substring_i: 74,
            result: 1,
        },
        Among {
            s: &[103, 101, 114, 114, 101, 110, 97],
            substring_i: 74,
            result: 1,
        },
        Among {
            s: &[117, 114, 114, 101, 110, 97],
            substring_i: 74,
            result: 1,
        },
        Among {
            s: &[122, 97, 105, 110, 97],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 105, 110, 97],
            substring_i: 78,
            result: 1,
        },
        Among {
            s: &[107, 105, 110, 97],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[109, 105, 110, 97],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[103, 97, 114, 110, 97],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[117, 110, 97],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[100, 117, 110, 97],
            substring_i: 83,
            result: 1,
        },
        Among {
            s: &[97, 115, 117, 110, 97],
            substring_i: 83,
            result: 1,
        },
        Among {
            s: &[116, 97, 115, 117, 110, 97],
            substring_i: 85,
            result: 1,
        },
        Among {
            s: &[111, 110, 100, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 111, 110, 100, 111, 97],
            substring_i: 87,
            result: 1,
        },
        Among {
            s: &[110, 103, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[122, 105, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 107, 111, 97],
            substring_i: 91,
            result: 1,
        },
        Among {
            s: &[122, 107, 111, 97],
            substring_i: 91,
            result: 1,
        },
        Among {
            s: &[110, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[122, 105, 110, 111, 97],
            substring_i: 94,
            result: 1,
        },
        Among {
            s: &[97, 114, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 114, 111, 97],
            substring_i: 96,
            result: 1,
        },
        Among {
            s: &[122, 97, 114, 111, 97],
            substring_i: 96,
            result: 1,
        },
        Among {
            s: &[101, 114, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 114, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 115, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 116, 111, 97],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[122, 116, 111, 97],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[116, 120, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00F1, 111, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 97],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[100, 97, 114, 97],
            substring_i: 109,
            result: 1,
        },
        Among {
            s: &[108, 105, 97, 114, 97],
            substring_i: 109,
            result: 1,
        },
        Among {
            s: &[116, 105, 97, 114, 97],
            substring_i: 109,
            result: 1,
        },
        Among {
            s: &[116, 97, 114, 97],
            substring_i: 109,
            result: 1,
        },
        Among {
            s: &[101, 116, 97, 114, 97],
            substring_i: 113,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 114, 97],
            substring_i: 109,
            result: 1,
        },
        Among {
            s: &[98, 101, 114, 97],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[107, 101, 114, 97],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[112, 101, 114, 97],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[111, 114, 97],
            substring_i: 108,
            result: 2,
        },
        Among {
            s: &[116, 122, 97, 114, 114, 97],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[107, 111, 114, 114, 97],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[116, 114, 97],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[115, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 115, 97],
            substring_i: 123,
            result: 1,
        },
        Among {
            s: &[116, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 116, 97],
            substring_i: 125,
            result: 1,
        },
        Among {
            s: &[107, 101, 116, 97],
            substring_i: 126,
            result: 1,
        },
        Among {
            s: &[115, 116, 97],
            substring_i: 125,
            result: 1,
        },
        Among {
            s: &[100, 117, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[109, 101, 110, 100, 117, 97],
            substring_i: 129,
            result: 1,
        },
        Among {
            s: &[111, 114, 100, 117, 97],
            substring_i: 129,
            result: 1,
        },
        Among {
            s: &[108, 101, 107, 117, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[98, 117, 114, 117, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 117, 114, 117, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 115, 117, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 117, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[109, 101, 110, 116, 117, 97],
            substring_i: 136,
            result: 1,
        },
        Among {
            s: &[101, 115, 116, 117, 97],
            substring_i: 136,
            result: 1,
        },
        Among {
            s: &[116, 120, 117, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[122, 117, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 117, 97],
            substring_i: 140,
            result: 1,
        },
        Among {
            s: &[122, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 122, 97],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[101, 114, 111, 122, 97],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[116, 122, 97],
            substring_i: 142,
            result: 2,
        },
        Among {
            s: &[107, 111, 105, 116, 122, 97],
            substring_i: 145,
            result: 1,
        },
        Among {
            s: &[97, 110, 116, 122, 97],
            substring_i: 145,
            result: 1,
        },
        Among {
            s: &[103, 105, 110, 116, 122, 97],
            substring_i: 145,
            result: 1,
        },
        Among {
            s: &[107, 105, 110, 116, 122, 97],
            substring_i: 145,
            result: 1,
        },
        Among {
            s: &[107, 117, 110, 116, 122, 97],
            substring_i: 145,
            result: 1,
        },
        Among {
            s: &[103, 97, 98, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 98, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 105, 100, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 108, 100, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 108, 100, 101],
            substring_i: 154,
            result: 1,
        },
        Among {
            s: &[116, 97, 108, 100, 101],
            substring_i: 154,
            result: 1,
        },
        Among {
            s: &[111, 114, 100, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[122, 97, 108, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 108, 101],
            substring_i: 159,
            result: 1,
        },
        Among {
            s: &[103, 105, 108, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 109, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 117, 109, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[110, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[122, 105, 111, 110, 101],
            substring_i: 164,
            result: 1,
        },
        Among {
            s: &[117, 110, 101],
            substring_i: 164,
            result: 1,
        },
        Among {
            s: &[103, 117, 110, 101],
            substring_i: 166,
            result: 1,
        },
        Among {
            s: &[112, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 117, 114, 114, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 111, 116, 101],
            substring_i: 170,
            result: 1,
        },
        Among {
            s: &[97, 114, 116, 101],
            substring_i: 170,
            result: 1,
        },
        Among {
            s: &[111, 115, 116, 101],
            substring_i: 170,
            result: 1,
        },
        Among {
            s: &[101, 116, 120, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 97, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 108, 100, 105],
            substring_i: 176,
            result: 1,
        },
        Among {
            s: &[116, 97, 108, 100, 105],
            substring_i: 177,
            result: 1,
        },
        Among {
            s: &[103, 101, 108, 100, 105],
            substring_i: 176,
            result: 8,
        },
        Among {
            s: &[104, 97, 110, 100, 105],
            substring_i: 176,
            result: 1,
        },
        Among {
            s: &[109, 101, 110, 100, 105],
            substring_i: 176,
            result: 1,
        },
        Among {
            s: &[103, 101, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 103, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 101, 103, 105],
            substring_i: 183,
            result: 1,
        },
        Among {
            s: &[116, 101, 103, 105],
            substring_i: 183,
            result: 1,
        },
        Among {
            s: &[110, 97, 104, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 104, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 111, 107, 105],
            substring_i: 188,
            result: 1,
        },
        Among {
            s: &[111, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 111, 105],
            substring_i: 190,
            result: 1,
        },
        Among {
            s: &[107, 111, 105],
            substring_i: 190,
            result: 1,
        },
        Among {
            s: &[97, 114, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 114, 105],
            substring_i: 193,
            result: 1,
        },
        Among {
            s: &[108, 97, 114, 105],
            substring_i: 193,
            result: 1,
        },
        Among {
            s: &[116, 97, 114, 105],
            substring_i: 193,
            result: 1,
        },
        Among {
            s: &[103, 97, 114, 114, 105],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[108, 97, 114, 114, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 105, 114, 114, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 117, 114, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 115, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 110, 116, 122, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00F1, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 107],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 107],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 114, 105, 107],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 105, 98, 101, 108],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 105, 108],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 97, 105, 108],
            substring_i: 209,
            result: 1,
        },
        Among {
            s: &[107, 97, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 116, 97, 110],
            substring_i: 212,
            result: 1,
        },
        Among {
            s: &[101, 110],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[114, 101, 110],
            substring_i: 214,
            result: 2,
        },
        Among {
            s: &[103, 97, 114, 114, 101, 110],
            substring_i: 215,
            result: 1,
        },
        Among {
            s: &[103, 101, 114, 114, 101, 110],
            substring_i: 215,
            result: 1,
        },
        Among {
            s: &[117, 114, 114, 101, 110],
            substring_i: 215,
            result: 1,
        },
        Among {
            s: &[116, 101, 110],
            substring_i: 214,
            result: 4,
        },
        Among {
            s: &[116, 122, 101, 110],
            substring_i: 214,
            result: 4,
        },
        Among {
            s: &[122, 97, 105, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 105, 110],
            substring_i: 221,
            result: 1,
        },
        Among {
            s: &[107, 105, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[109, 105, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 117, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 115, 117, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 115, 117, 110],
            substring_i: 226,
            result: 1,
        },
        Among {
            s: &[97, 105, 122, 117, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 110, 100, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 111, 110, 100, 111],
            substring_i: 229,
            result: 1,
        },
        Among {
            s: &[103, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[110, 103, 111],
            substring_i: 231,
            result: 1,
        },
        Among {
            s: &[122, 105, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 114, 97, 107, 111],
            substring_i: 234,
            result: 5,
        },
        Among {
            s: &[116, 97, 107, 111],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[101, 116, 97, 107, 111],
            substring_i: 236,
            result: 1,
        },
        Among {
            s: &[101, 107, 111],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[116, 97, 114, 105, 107, 111],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[115, 107, 111],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[116, 117, 107, 111],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[109, 105, 110, 117, 116, 117, 107, 111],
            substring_i: 241,
            result: 6,
        },
        Among {
            s: &[122, 107, 111],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[110, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[122, 105, 110, 111],
            substring_i: 244,
            result: 1,
        },
        Among {
            s: &[114, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 111],
            substring_i: 246,
            result: 1,
        },
        Among {
            s: &[105, 103, 97, 114, 111],
            substring_i: 247,
            result: 9,
        },
        Among {
            s: &[116, 97, 114, 111],
            substring_i: 247,
            result: 1,
        },
        Among {
            s: &[122, 97, 114, 111],
            substring_i: 247,
            result: 1,
        },
        Among {
            s: &[101, 114, 111],
            substring_i: 246,
            result: 1,
        },
        Among {
            s: &[103, 105, 114, 111],
            substring_i: 246,
            result: 1,
        },
        Among {
            s: &[111, 114, 111],
            substring_i: 246,
            result: 1,
        },
        Among {
            s: &[111, 115, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 116, 111],
            substring_i: 255,
            result: 1,
        },
        Among {
            s: &[122, 116, 111],
            substring_i: 255,
            result: 1,
        },
        Among {
            s: &[116, 120, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 105, 110, 116, 122, 111],
            substring_i: 259,
            result: 1,
        },
        Among {
            s: &[0x00F1, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[122, 112],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 97, 114],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[98, 101, 104, 97, 114],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[122, 101, 104, 97, 114],
            substring_i: 263,
            result: 7,
        },
        Among {
            s: &[108, 105, 97, 114],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[116, 105, 97, 114],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[116, 97, 114],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 114],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[111, 114],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[107, 111, 114],
            substring_i: 271,
            result: 1,
        },
        Among {
            s: &[111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 101, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[109, 101, 110, 100, 117],
            substring_i: 275,
            result: 1,
        },
        Among {
            s: &[111, 114, 100, 117],
            substring_i: 275,
            result: 1,
        },
        Among {
            s: &[108, 101, 107, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[98, 117, 114, 117],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[100, 117, 114, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 115, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 116, 117],
            substring_i: 282,
            result: 4,
        },
        Among {
            s: &[109, 101, 110, 116, 117],
            substring_i: 282,
            result: 1,
        },
        Among {
            s: &[101, 115, 116, 117],
            substring_i: 282,
            result: 1,
        },
        Among {
            s: &[116, 120, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[122, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 117],
            substring_i: 287,
            result: 1,
        },
        Among {
            s: &[103, 105, 110, 116, 122, 117],
            substring_i: 288,
            result: 1,
        },
        Among {
            s: &[122],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 122],
            substring_i: 290,
            result: 1,
        },
        Among {
            s: &[101, 114, 111, 122],
            substring_i: 290,
            result: 1,
        },
        Among {
            s: &[116, 122],
            substring_i: 290,
            result: 1,
        },
        Among {
            s: &[107, 111, 105, 116, 122],
            substring_i: 293,
            result: 1,
        },
    ];

    const A_2: &[Among] = &[
        Among {
            s: &[122, 108, 101, 97],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[107, 101, 114, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 97, 100, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 100, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 97, 116, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 97, 116, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[103, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[107, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 107],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[108, 97, 110, 105, 107],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[114, 105, 107],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[108, 97, 114, 105, 107],
            substring_i: 12,
            result: 1,
        },
        Among {
            s: &[122, 116, 105, 107],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[103, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[114, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 111],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[116, 111],
            substring_i: -1,
            result: 1,
        },
    ];

    const G_V: &[u8] = &[17, 65, 16];

    struct State {
        env: Env,
        i_p2: usize,
        i_p1: usize,
        i_pv: usize,
    }

    impl State {
        fn r_mark_regions(&mut self) -> bool {
            self.i_pv = self.env.limit;
            self.i_p1 = self.env.limit;
            self.i_p2 = self.env.limit;
            let mut v_1 = self.env.cursor;
            'lab0: {
                'lab1: {
                    let mut v_2 = self.env.cursor;
                    'lab2: {
                        if !(self.env.in_grouping(G_V, 97, 117)) {
                            break 'lab2;
                        }
                        'lab3: {
                            let mut v_3 = self.env.cursor;
                            'lab4: {
                                if !(self.env.out_grouping(G_V, 97, 117)) {
                                    break 'lab4;
                                }
                                'golab5: loop {
                                    'lab6: {
                                        if !(self.env.in_grouping(G_V, 97, 117)) {
                                            break 'lab6;
                                        }
                                        break 'golab5;
                                    }
                                    if self.env.cursor >= self.env.limit {
                                        break 'lab4;
                                    }
                                    self.env.cursor += 1;
                                }
                                break 'lab3;
                            }
                            self.env.cursor = v_3;
                            if !(self.env.in_grouping(G_V, 97, 117)) {
                                break 'lab2;
                            }
                            'golab7: loop {
                                'lab8: {
                                    if !(self.env.out_grouping(G_V, 97, 117)) {
                                        break 'lab8;
                                    }
                                    break 'golab7;
                                }
                                if self.env.cursor >= self.env.limit {
                                    break 'lab2;
                                }
                                self.env.cursor += 1;
                            }
                        }
                        break 'lab1;
                    }
                    self.env.cursor = v_2;
                    if !(self.env.out_grouping(G_V, 97, 117)) {
                        break 'lab0;
                    }
                    'lab9: {
                        let mut v_6 = self.env.cursor;
                        'lab10: {
                            if !(self.env.out_grouping(G_V, 97, 117)) {
                                break 'lab10;
                            }
                            'golab11: loop {
                                'lab12: {
                                    if !(self.env.in_grouping(G_V, 97, 117)) {
                                        break 'lab12;
                                    }
                                    break 'golab11;
                                }
                                if self.env.cursor >= self.env.limit {
                                    break 'lab10;
                                }
                                self.env.cursor += 1;
                            }
                            break 'lab9;
                        }
                        self.env.cursor = v_6;
                        if !(self.env.in_grouping(G_V, 97, 117)) {
                            break 'lab0;
                        }
                        if self.env.cursor >= self.env.limit {
                            break 'lab0;
                        }
                        self.env.cursor += 1;
                    }
                }
                self.i_pv = self.env.cursor;
            }
            self.env.cursor = v_1;
            let mut v_8 = self.env.cursor;
            'lab13: {
                'golab14: loop {
                    'lab15: {
                        if !(self.env.in_grouping(G_V, 97, 117)) {
                            break 'lab15;
                        }
                        break 'golab14;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab13;
                    }
                    self.env.cursor += 1;
                }
                'golab16: loop {
                    'lab17: {
                        if !(self.env.out_grouping(G_V, 97, 117)) {
                            break 'lab17;
                        }
                        break 'golab16;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab13;
                    }
                    self.env.cursor += 1;
                }
                self.i_p1 = self.env.cursor;
                'golab18: loop {
                    'lab19: {
                        if !(self.env.in_grouping(G_V, 97, 117)) {
                            break 'lab19;
                        }
                        break 'golab18;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab13;
                    }
                    self.env.cursor += 1;
                }
                'golab20: loop {
                    'lab21: {
                        if !(self.env.out_grouping(G_V, 97, 117)) {
                            break 'lab21;
                        }
                        break 'golab20;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab13;
                    }
                    self.env.cursor += 1;
                }
                self.i_p2 = self.env.cursor;
            }
            self.env.cursor = v_8;
            return true;
        }

        fn r_RV(&mut self) -> bool {
            if !(self.i_pv <= self.env.cursor) {
                return false;
            }
            return true;
        }

        fn r_R2(&mut self) -> bool {
            if !(self.i_p2 <= self.env.cursor) {
                return false;
            }
            return true;
        }

        fn r_R1(&mut self) -> bool {
            if !(self.i_p1 <= self.env.cursor) {
                return false;
            }
            return true;
        }

        fn r_aditzak(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_0);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            match among_var {
                1 => {
                    if !self.r_RV() {
                        return false;
                    }
                    self.env.slice_del();
                }
                2 => {
                    if !self.r_R2() {
                        return false;
                    }
                    self.env.slice_del();
                }
                3 => {
                    self.env.slice_from("atseden");
                }
                4 => {
                    self.env.slice_from("arabera");
                }
                5 => {
                    self.env.slice_from("baditu");
                }
                _ => {}
            }
            return true;
        }

        fn r_izenak(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_1);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            match among_var {
                1 => {
                    if !self.r_RV() {
                        return false;
                    }
                    self.env.slice_del();
                }
                2 => {
                    if !self.r_R2() {
                        return false;
                    }
                    self.env.slice_del();
                }
                3 => {
                    self.env.slice_from("jok");
                }
                4 => {
                    if !self.r_R1() {
                        return false;
                    }
                    self.env.slice_del();
                }
                5 => {
                    self.env.slice_from("tra");
                }
                6 => {
                    self.env.slice_from("minutu");
                }
                7 => {
                    self.env.slice_from("zehar");
                }
                8 => {
                    self.env.slice_from("geldi");
                }
                9 => {
                    self.env.slice_from("igaro");
                }
                10 => {
                    self.env.slice_from("aurka");
                }
                _ => {}
            }
            return true;
        }

        fn r_adjetiboak(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_2);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            match among_var {
                1 => {
                    if !self.r_RV() {
                        return false;
                    }
                    self.env.slice_del();
                }
                2 => {
                    self.env.slice_from("z");
                }
                _ => {}
            }
            return true;
        }

        fn stem(&mut self) -> bool {
            self.r_mark_regions();
            self.env.limit_backward = self.env.cursor;
            self.env.cursor = self.env.limit;
            'replab0: loop {
                let mut v_2 = self.env.limit - self.env.cursor;
                'lab0: {
                    if !self.r_aditzak() {
                        break 'lab0;
                    }
                    continue 'replab0;
                }
                self.env.cursor = self.env.limit - v_2;
                break;
            }
            'replab1: loop {
                let mut v_3 = self.env.limit - self.env.cursor;
                'lab1: {
                    if !self.r_izenak() {
                        break 'lab1;
                    }
                    continue 'replab1;
                }
                self.env.cursor = self.env.limit - v_3;
                break;
            }
            let mut v_4 = self.env.limit - self.env.cursor;
            self.r_adjetiboak();
            self.env.cursor = self.env.limit - v_4;
            self.env.cursor = self.env.limit_backward;
            return true;
        }
    }

    pub(super) fn stem(word: &str) -> String {
        let mut st = State {
            env: Env::new(word),
            i_p2: 0,
            i_p1: 0,
            i_pv: 0,
        };
        st.stem();
        st.env.into_string()
    }
}

mod catalan {
    use super::{Among, Env};

    const A_0: &[Among] = &[
        Among {
            s: &[],
            substring_i: -1,
            result: 7,
        },
        Among {
            s: &[0x00B7],
            substring_i: 0,
            result: 6,
        },
        Among {
            s: &[0x00E0],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x00E1],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x00E8],
            substring_i: 0,
            result: 2,
        },
        Among {
            s: &[0x00E9],
            substring_i: 0,
            result: 2,
        },
        Among {
            s: &[0x00EC],
            substring_i: 0,
            result: 3,
        },
        Among {
            s: &[0x00ED],
            substring_i: 0,
            result: 3,
        },
        Among {
            s: &[0x00EF],
            substring_i: 0,
            result: 3,
        },
        Among {
            s: &[0x00F2],
            substring_i: 0,
            result: 4,
        },
        Among {
            s: &[0x00F3],
            substring_i: 0,
            result: 4,
        },
        Among {
            s: &[0x00FA],
            substring_i: 0,
            result: 5,
        },
        Among {
            s: &[0x00FC],
            substring_i: 0,
            result: 5,
        },
    ];

    const A_1: &[Among] = &[
        Among {
            s: &[108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[45, 108, 97],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[115, 101, 108, 97],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[108, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[109, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[45, 109, 101],
            substring_i: 4,
            result: 1,
        },
        Among {
            s: &[115, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[45, 116, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[104, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[39, 104, 105],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[108, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[45, 108, 105],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[39, 108],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[39, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[45, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[39, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[45, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[104, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[39, 104, 111],
            substring_i: 17,
            result: 1,
        },
        Among {
            s: &[108, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[115, 101, 108, 111],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[39, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[108, 97, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[115, 101, 108, 97, 115],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[108, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[45, 108, 101, 115],
            substring_i: 24,
            result: 1,
        },
        Among {
            s: &[39, 108, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[45, 108, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[39, 110, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[45, 110, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 110, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[108, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[115, 101, 108, 111, 115],
            substring_i: 31,
            result: 1,
        },
        Among {
            s: &[110, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[45, 110, 111, 115],
            substring_i: 33,
            result: 1,
        },
        Among {
            s: &[118, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[117, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[45, 117, 115],
            substring_i: 36,
            result: 1,
        },
        Among {
            s: &[39, 116],
            substring_i: -1,
            result: 1,
        },
    ];

    const A_2: &[Among] = &[
        Among {
            s: &[105, 99, 97],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[108, 0x00F3, 103, 105, 99, 97],
            substring_i: 0,
            result: 3,
        },
        Among {
            s: &[101, 110, 99, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 100, 97],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[97, 110, 99, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 110, 99, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E8, 110, 99, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 99, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[108, 111, 103, 105, 97],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[105, 110, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 105, 110, 105, 97],
            substring_i: 9,
            result: 1,
        },
        Among {
            s: &[101, 114, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 114, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 116, 0x00F2, 114, 105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 108, 108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 108, 108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 118, 111, 108, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 109, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 115, 115, 105, 109, 97],
            substring_i: 17,
            result: 1,
        },
        Among {
            s: &[113, 117, 0x00ED, 115, 115, 105, 109, 97],
            substring_i: 18,
            result: 5,
        },
        Among {
            s: &[97, 110, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 110, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[115, 102, 101, 114, 97],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[111, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 111, 114, 97],
            substring_i: 24,
            result: 1,
        },
        Among {
            s: &[97, 100, 111, 114, 97],
            substring_i: 25,
            result: 1,
        },
        Among {
            s: &[97, 100, 117, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 115, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 115, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 115, 115, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 115, 115, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 115, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 116, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 116, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 116, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 97, 108, 105, 115, 116, 97],
            substring_i: 36,
            result: 1,
        },
        Among {
            s: &[105, 111, 110, 105, 115, 116, 97],
            substring_i: 36,
            result: 1,
        },
        Among {
            s: &[105, 118, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 116, 105, 118, 97],
            substring_i: 39,
            result: 1,
        },
        Among {
            s: &[110, 0x00E7, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[108, 111, 103, 0x00ED, 97],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[105, 99],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x00ED, 115, 116, 105, 99],
            substring_i: 43,
            result: 1,
        },
        Among {
            s: &[101, 110, 99],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 115, 99],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[117, 100],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 116, 103, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[98, 108, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 98, 108, 101],
            substring_i: 49,
            result: 1,
        },
        Among {
            s: &[105, 98, 108, 101],
            substring_i: 49,
            result: 1,
        },
        Among {
            s: &[105, 115, 109, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 97, 108, 105, 115, 109, 101],
            substring_i: 52,
            result: 1,
        },
        Among {
            s: &[105, 111, 110, 105, 115, 109, 101],
            substring_i: 52,
            result: 1,
        },
        Among {
            s: &[105, 118, 105, 115, 109, 101],
            substring_i: 52,
            result: 1,
        },
        Among {
            s: &[97, 105, 114, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 99, 116, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 116, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 99, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 99, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[108, 111, 103, 105],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[97, 114, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 111, 114, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 108],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 108],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 108, 108],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 108, 108],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 118, 111, 108],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 97, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 115, 101, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EC, 115, 115, 101, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 115, 115, 101, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 115, 115, 105, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[113, 117, 0x00ED, 115, 115, 105, 109],
            substring_i: 73,
            result: 5,
        },
        Among {
            s: &[97, 109, 101, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EC, 115, 115, 105, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 102, 105, 99, 97, 114],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[101, 103, 97, 114],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[101, 106, 97, 114],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[105, 116, 97, 114],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[105, 116, 122, 97, 114],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[102, 101, 114],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 114],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 111, 114],
            substring_i: 84,
            result: 1,
        },
        Among {
            s: &[100, 117, 114],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 111, 114, 97, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 99, 115],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[108, 0x00F3, 103, 105, 99, 115],
            substring_i: 88,
            result: 3,
        },
        Among {
            s: &[117, 100, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[110, 99, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 100, 101, 115],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[97, 110, 99, 105, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 110, 99, 105, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E8, 110, 99, 105, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 99, 105, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[108, 111, 103, 105, 101, 115],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[105, 110, 105, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 110, 105, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 105, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 114, 105, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 116, 0x00F2, 114, 105, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[98, 108, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 98, 108, 101, 115],
            substring_i: 103,
            result: 1,
        },
        Among {
            s: &[105, 98, 108, 101, 115],
            substring_i: 103,
            result: 1,
        },
        Among {
            s: &[105, 109, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 115, 115, 105, 109, 101, 115],
            substring_i: 106,
            result: 1,
        },
        Among {
            s: &[113, 117, 0x00ED, 115, 115, 105, 109, 101, 115],
            substring_i: 107,
            result: 5,
        },
        Among {
            s: &[102, 111, 114, 109, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 109, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 97, 108, 105, 115, 109, 101, 115],
            substring_i: 110,
            result: 1,
        },
        Among {
            s: &[105, 110, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 114, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 111, 114, 101, 115],
            substring_i: 114,
            result: 1,
        },
        Among {
            s: &[105, 100, 111, 114, 101, 115],
            substring_i: 115,
            result: 1,
        },
        Among {
            s: &[100, 117, 114, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 115, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 115, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 115, 115, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 99, 116, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 116, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 116, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 97, 108, 105, 115, 116, 101, 115],
            substring_i: 124,
            result: 1,
        },
        Among {
            s: &[105, 111, 110, 105, 115, 116, 101, 115],
            substring_i: 124,
            result: 1,
        },
        Among {
            s: &[105, 113, 117, 101, 115],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[108, 0x00F3, 103, 105, 113, 117, 101, 115],
            substring_i: 127,
            result: 3,
        },
        Among {
            s: &[105, 118, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 116, 105, 118, 101, 115],
            substring_i: 129,
            result: 1,
        },
        Among {
            s: &[108, 111, 103, 0x00ED, 101, 115],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[97, 108, 108, 101, 110, 103, 0x00FC, 101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 99, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 99, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[108, 111, 103, 105, 115],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[97, 114, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 111, 114, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[108, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 108, 115],
            substring_i: 138,
            result: 1,
        },
        Among {
            s: &[101, 108, 108, 115],
            substring_i: 138,
            result: 1,
        },
        Among {
            s: &[105, 109, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 115, 115, 105, 109, 115],
            substring_i: 141,
            result: 1,
        },
        Among {
            s: &[113, 117, 0x00ED, 115, 115, 105, 109, 115],
            substring_i: 142,
            result: 5,
        },
        Among {
            s: &[105, 111, 110, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[99, 105, 111, 110, 115],
            substring_i: 144,
            result: 1,
        },
        Among {
            s: &[97, 99, 105, 111, 110, 115],
            substring_i: 145,
            result: 2,
        },
        Among {
            s: &[101, 115, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 115, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 115, 115, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 115, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111, 114, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 111, 114, 115],
            substring_i: 152,
            result: 1,
        },
        Among {
            s: &[97, 100, 111, 114, 115],
            substring_i: 153,
            result: 1,
        },
        Among {
            s: &[105, 100, 111, 114, 115],
            substring_i: 153,
            result: 1,
        },
        Among {
            s: &[97, 116, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 97, 116, 115],
            substring_i: 156,
            result: 1,
        },
        Among {
            s: &[98, 105, 108, 105, 116, 97, 116, 115],
            substring_i: 157,
            result: 1,
        },
        Among {
            s: &[105, 118, 105, 116, 97, 116, 115],
            substring_i: 157,
            result: 1,
        },
        Among {
            s: &[97, 116, 105, 118, 105, 116, 97, 116, 115],
            substring_i: 159,
            result: 1,
        },
        Among {
            s: &[0x00EF, 116, 97, 116, 115],
            substring_i: 156,
            result: 1,
        },
        Among {
            s: &[101, 116, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 110, 116, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 110, 116, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[109, 101, 110, 116, 115],
            substring_i: 164,
            result: 1,
        },
        Among {
            s: &[97, 109, 101, 110, 116, 115],
            substring_i: 165,
            result: 1,
        },
        Among {
            s: &[111, 116, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[117, 116, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 117, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 114, 105, 117, 115],
            substring_i: 169,
            result: 1,
        },
        Among {
            s: &[97, 116, 105, 117, 115],
            substring_i: 169,
            result: 1,
        },
        Among {
            s: &[0x00E8, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 0x00ED, 115],
            substring_i: 174,
            result: 1,
        },
        Among {
            s: &[0x00F3, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 97, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[98, 105, 108, 105, 116, 97, 116],
            substring_i: 177,
            result: 1,
        },
        Among {
            s: &[105, 118, 105, 116, 97, 116],
            substring_i: 177,
            result: 1,
        },
        Among {
            s: &[97, 116, 105, 118, 105, 116, 97, 116],
            substring_i: 179,
            result: 1,
        },
        Among {
            s: &[0x00EF, 116, 97, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 110, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 110, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 101, 110, 116],
            substring_i: 184,
            result: 1,
        },
        Among {
            s: &[109, 101, 110, 116],
            substring_i: 184,
            result: 1,
        },
        Among {
            s: &[97, 109, 101, 110, 116],
            substring_i: 186,
            result: 1,
        },
        Among {
            s: &[105, 115, 97, 109, 101, 110, 116],
            substring_i: 187,
            result: 1,
        },
        Among {
            s: &[111, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 115, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EC, 115, 115, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 115, 115, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 114, 105, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 115, 115, 105, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 116, 105, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00F3],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 0x00F3],
            substring_i: 196,
            result: 1,
        },
        Among {
            s: &[99, 105, 0x00F3],
            substring_i: 197,
            result: 1,
        },
        Among {
            s: &[97, 99, 105, 0x00F3],
            substring_i: 198,
            result: 1,
        },
    ];

    const A_3: &[Among] = &[
        Among {
            s: &[97, 98, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 115, 99, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 99, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 115, 99, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 100, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 100, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[117, 100, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 100, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 105, 97],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[105, 114, 105, 97],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[97, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 101, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 100, 111, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 114, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 118, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 120, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 122, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00ED, 97],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[101, 114, 0x00ED, 97],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00ED, 97],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x00EF, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 99],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 115, 99],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 100],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 100],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 100],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[114, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 114, 101],
            substring_i: 30,
            result: 1,
        },
        Among {
            s: &[97, 115, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 101, 115, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 115, 116, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 116, 101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 110, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 115, 113, 117, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 105, 120, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 122, 105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[105, 114, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00E0, 114, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00ED, 114, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00E0, 115, 115, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00E9, 115, 115, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[105, 103, 117, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00EF, 103, 117, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[97, 118, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00E0, 118, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00E1, 118, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00EC, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00ED, 101, 109],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00ED, 101, 109],
            substring_i: 55,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00ED, 101, 109],
            substring_i: 55,
            result: 1,
        },
        Among {
            s: &[97, 115, 115, 105, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 115, 115, 105, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 115, 105, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 115, 115, 105, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E8, 115, 115, 105, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9, 115, 115, 105, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 115, 115, 105, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 109],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 98, 97, 110],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[97, 114, 105, 97, 110],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[97, 114, 97, 110],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[105, 101, 114, 97, 110],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[105, 114, 97, 110],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[0x00ED, 97, 110],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00ED, 97, 110],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[101, 114, 0x00ED, 97, 110],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00ED, 97, 110],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[101, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[97, 114, 105, 101, 110],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[105, 114, 105, 101, 110],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[97, 114, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[101, 114, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[105, 114, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00E0, 114, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00EF, 114, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[97, 115, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[105, 101, 115, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[97, 115, 115, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[101, 115, 115, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[105, 115, 115, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00E9, 115, 115, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00EF, 115, 115, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[101, 115, 113, 117, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[105, 115, 113, 117, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00EF, 115, 113, 117, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[97, 118, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[105, 120, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[101, 105, 120, 101, 110],
            substring_i: 96,
            result: 1,
        },
        Among {
            s: &[0x00EF, 120, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00EF, 101, 110],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[105, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 110, 105, 110],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[115, 105, 110],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[105, 115, 105, 110],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[97, 115, 115, 105, 110],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[101, 115, 115, 105, 110],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[105, 115, 115, 105, 110],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[0x00EF, 115, 115, 105, 110],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[101, 115, 113, 117, 105, 110],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[101, 105, 120, 105, 110],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[97, 114, 111, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 101, 114, 111, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00E1, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 0x00E1, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00E1, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 0x00EF, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 100, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 100, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 110, 100, 111],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[105, 101, 110, 100, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 120, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 105, 120, 111],
            substring_i: 121,
            result: 1,
        },
        Among {
            s: &[0x00EF, 120, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 122, 111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 122, 97, 114],
            substring_i: 125,
            result: 1,
        },
        Among {
            s: &[101, 114],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 105, 120, 101, 114],
            substring_i: 127,
            result: 1,
        },
        Among {
            s: &[105, 114],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 100, 111, 114],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 98, 97, 115],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[97, 100, 97, 115],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[105, 100, 97, 115],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[97, 114, 97, 115],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[105, 101, 114, 97, 115],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[0x00ED, 97, 115],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00ED, 97, 115],
            substring_i: 137,
            result: 1,
        },
        Among {
            s: &[101, 114, 0x00ED, 97, 115],
            substring_i: 137,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00ED, 97, 115],
            substring_i: 137,
            result: 1,
        },
        Among {
            s: &[105, 100, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 100, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[105, 100, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[117, 100, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x00EF, 100, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[97, 116, 103, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[105, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[97, 114, 105, 101, 115],
            substring_i: 148,
            result: 1,
        },
        Among {
            s: &[105, 114, 105, 101, 115],
            substring_i: 148,
            result: 1,
        },
        Among {
            s: &[97, 114, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[105, 114, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[97, 100, 111, 114, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x00EF, 114, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[97, 115, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[105, 101, 115, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[97, 115, 115, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[101, 115, 115, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[105, 115, 115, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x00EF, 115, 115, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[113, 117, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[101, 115, 113, 117, 101, 115],
            substring_i: 161,
            result: 1,
        },
        Among {
            s: &[0x00EF, 115, 113, 117, 101, 115],
            substring_i: 161,
            result: 1,
        },
        Among {
            s: &[97, 118, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[105, 120, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[101, 105, 120, 101, 115],
            substring_i: 165,
            result: 1,
        },
        Among {
            s: &[0x00EF, 120, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x00EF, 101, 115],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[97, 98, 97, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 97, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 101, 114, 97, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 97, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00ED, 97, 105, 115],
            substring_i: 172,
            result: 1,
        },
        Among {
            s: &[101, 114, 0x00ED, 97, 105, 115],
            substring_i: 172,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00ED, 97, 105, 115],
            substring_i: 172,
            result: 1,
        },
        Among {
            s: &[97, 115, 101, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 101, 115, 101, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 115, 116, 101, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 116, 101, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 110, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[115, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 105, 115],
            substring_i: 181,
            result: 1,
        },
        Among {
            s: &[97, 115, 115, 105, 115],
            substring_i: 181,
            result: 1,
        },
        Among {
            s: &[101, 115, 115, 105, 115],
            substring_i: 181,
            result: 1,
        },
        Among {
            s: &[105, 115, 115, 105, 115],
            substring_i: 181,
            result: 1,
        },
        Among {
            s: &[0x00EF, 115, 115, 105, 115],
            substring_i: 181,
            result: 1,
        },
        Among {
            s: &[101, 115, 113, 117, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 105, 120, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 122, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00E9, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 0x00E9, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00E9, 105, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 109, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 100, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 100, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 109, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 98, 97, 109, 111, 115],
            substring_i: 197,
            result: 1,
        },
        Among {
            s: &[0x00E1, 114, 97, 109, 111, 115],
            substring_i: 197,
            result: 1,
        },
        Among {
            s: &[105, 0x00E9, 114, 97, 109, 111, 115],
            substring_i: 197,
            result: 1,
        },
        Among {
            s: &[0x00ED, 97, 109, 111, 115],
            substring_i: 197,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00ED, 97, 109, 111, 115],
            substring_i: 201,
            result: 1,
        },
        Among {
            s: &[101, 114, 0x00ED, 97, 109, 111, 115],
            substring_i: 201,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00ED, 97, 109, 111, 115],
            substring_i: 201,
            result: 1,
        },
        Among {
            s: &[97, 114, 101, 109, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 101, 109, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114, 101, 109, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 115, 101, 109, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 0x00E9, 115, 101, 109, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 109, 111, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 100, 111, 114, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 115, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 97, 115, 115],
            substring_i: 212,
            result: 1,
        },
        Among {
            s: &[101, 115, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 116, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 110, 116, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00E0, 115],
            substring_i: 218,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00E0, 115],
            substring_i: 218,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00E1, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 0x00E1, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00E1, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00E9, 115],
            substring_i: 224,
            result: 1,
        },
        Among {
            s: &[0x00ED, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 0x00EF, 115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 110, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 110, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 110, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[117, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 97, 117],
            substring_i: 235,
            result: 1,
        },
        Among {
            s: &[105, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 110, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 114, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 114, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 115, 115, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 115, 115, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 101, 115, 115, 101, 117],
            substring_i: 244,
            result: 1,
        },
        Among {
            s: &[0x00E0, 115, 115, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9, 115, 115, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 103, 117, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 103, 117, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 118, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 118, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 122, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EC, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00EC, 101, 117],
            substring_i: 253,
            result: 1,
        },
        Among {
            s: &[0x00ED, 101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00ED, 101, 117],
            substring_i: 255,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00ED, 101, 117],
            substring_i: 255,
            result: 1,
        },
        Among {
            s: &[97, 115, 115, 105, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115, 115, 105, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 115, 115, 105, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E8, 115, 115, 105, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9, 115, 115, 105, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 115, 115, 105, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 120],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 105, 120],
            substring_i: 265,
            result: 1,
        },
        Among {
            s: &[0x00EF, 120],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 122],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 0x00E0],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00E0],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00E0],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 116, 122, 0x00E0],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00E1],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 0x00E1],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00E1],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00E8],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 0x00E9],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 114, 0x00E9],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00E9],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 0x00EF],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 0x00F3],
            substring_i: -1,
            result: 1,
        },
    ];

    const A_4: &[Among] = &[
        Among {
            s: &[97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 110],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[111],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 114],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[115],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 115],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[111, 115],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[0x00EF, 115],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[105, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 117],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[105, 113, 117],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[105, 116, 122],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EC],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00F3],
            substring_i: -1,
            result: 1,
        },
    ];

    const G_V: &[u8] = &[
        17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 129, 81, 6, 10,
    ];

    struct State {
        env: Env,
        i_p2: usize,
        i_p1: usize,
    }

    impl State {
        fn r_mark_regions(&mut self) -> bool {
            self.i_p1 = self.env.limit;
            self.i_p2 = self.env.limit;
            let mut v_1 = self.env.cursor;
            'lab0: {
                'golab1: loop {
                    'lab2: {
                        if !(self.env.in_grouping(G_V, 97, 252)) {
                            break 'lab2;
                        }
                        break 'golab1;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab0;
                    }
                    self.env.cursor += 1;
                }
                'golab3: loop {
                    'lab4: {
                        if !(self.env.out_grouping(G_V, 97, 252)) {
                            break 'lab4;
                        }
                        break 'golab3;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab0;
                    }
                    self.env.cursor += 1;
                }
                self.i_p1 = self.env.cursor;
                'golab5: loop {
                    'lab6: {
                        if !(self.env.in_grouping(G_V, 97, 252)) {
                            break 'lab6;
                        }
                        break 'golab5;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab0;
                    }
                    self.env.cursor += 1;
                }
                'golab7: loop {
                    'lab8: {
                        if !(self.env.out_grouping(G_V, 97, 252)) {
                            break 'lab8;
                        }
                        break 'golab7;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab0;
                    }
                    self.env.cursor += 1;
                }
                self.i_p2 = self.env.cursor;
            }
            self.env.cursor = v_1;
            return true;
        }

        fn r_cleaning(&mut self) -> bool {
            let mut among_var;
            'replab0: loop {
                let mut v_1 = self.env.cursor;
                'lab0: {
                    self.env.bra = self.env.cursor;
                    among_var = self.env.find_among(A_0);
                    if among_var == 0 {
                        break 'lab0;
                    }
                    self.env.ket = self.env.cursor;
                    match among_var {
                        1 => {
                            self.env.slice_from("a");
                        }
                        2 => {
                            self.env.slice_from("e");
                        }
                        3 => {
                            self.env.slice_from("i");
                        }
                        4 => {
                            self.env.slice_from("o");
                        }
                        5 => {
                            self.env.slice_from("u");
                        }
                        6 => {
                            self.env.slice_from(".");
                        }
                        7 => {
                            if self.env.cursor >= self.env.limit {
                                break 'lab0;
                            }
                            self.env.cursor += 1;
                        }
                        _ => {}
                    }
                    continue 'replab0;
                }
                self.env.cursor = v_1;
                break;
            }
            return true;
        }

        fn r_R1(&mut self) -> bool {
            if !(self.i_p1 <= self.env.cursor) {
                return false;
            }
            return true;
        }

        fn r_R2(&mut self) -> bool {
            if !(self.i_p2 <= self.env.cursor) {
                return false;
            }
            return true;
        }

        fn r_attached_pronoun(&mut self) -> bool {
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_1) == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            self.env.slice_del();
            return true;
        }

        fn r_standard_suffix(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_2);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            match among_var {
                1 => {
                    if !self.r_R1() {
                        return false;
                    }
                    self.env.slice_del();
                }
                2 => {
                    if !self.r_R2() {
                        return false;
                    }
                    self.env.slice_del();
                }
                3 => {
                    if !self.r_R2() {
                        return false;
                    }
                    self.env.slice_from("log");
                }
                4 => {
                    if !self.r_R2() {
                        return false;
                    }
                    self.env.slice_from("ic");
                }
                5 => {
                    if !self.r_R1() {
                        return false;
                    }
                    self.env.slice_from("c");
                }
                _ => {}
            }
            return true;
        }

        fn r_verb_suffix(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_3);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            match among_var {
                1 => {
                    if !self.r_R1() {
                        return false;
                    }
                    self.env.slice_del();
                }
                2 => {
                    if !self.r_R2() {
                        return false;
                    }
                    self.env.slice_del();
                }
                _ => {}
            }
            return true;
        }

        fn r_residual_suffix(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_4);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            match among_var {
                1 => {
                    if !self.r_R1() {
                        return false;
                    }
                    self.env.slice_del();
                }
                2 => {
                    if !self.r_R1() {
                        return false;
                    }
                    self.env.slice_from("ic");
                }
                _ => {}
            }
            return true;
        }

        fn stem(&mut self) -> bool {
            self.r_mark_regions();
            self.env.limit_backward = self.env.cursor;
            self.env.cursor = self.env.limit;
            let mut v_2 = self.env.limit - self.env.cursor;
            self.r_attached_pronoun();
            self.env.cursor = self.env.limit - v_2;
            let mut v_3 = self.env.limit - self.env.cursor;
            'lab0: {
                'lab1: {
                    let mut v_4 = self.env.limit - self.env.cursor;
                    'lab2: {
                        if !self.r_standard_suffix() {
                            break 'lab2;
                        }
                        break 'lab1;
                    }
                    self.env.cursor = self.env.limit - v_4;
                    if !self.r_verb_suffix() {
                        break 'lab0;
                    }
                }
            }
            self.env.cursor = self.env.limit - v_3;
            let mut v_5 = self.env.limit - self.env.cursor;
            self.r_residual_suffix();
            self.env.cursor = self.env.limit - v_5;
            self.env.cursor = self.env.limit_backward;
            let mut v_6 = self.env.cursor;
            self.r_cleaning();
            self.env.cursor = v_6;
            return true;
        }
    }

    pub(super) fn stem(word: &str) -> String {
        let mut st = State {
            env: Env::new(word),
            i_p2: 0,
            i_p1: 0,
        };
        st.stem();
        st.env.into_string()
    }
}

mod irish {
    use super::{Among, Env};

    const A_0: &[Among] = &[
        Among {
            s: &[98, 39],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[98, 104],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[98, 104, 102],
            substring_i: 1,
            result: 2,
        },
        Among {
            s: &[98, 112],
            substring_i: -1,
            result: 8,
        },
        Among {
            s: &[99, 104],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[100, 39],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[100, 39, 102, 104],
            substring_i: 5,
            result: 2,
        },
        Among {
            s: &[100, 104],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[100, 116],
            substring_i: -1,
            result: 9,
        },
        Among {
            s: &[102, 104],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[103, 99],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[103, 104],
            substring_i: -1,
            result: 7,
        },
        Among {
            s: &[104, 45],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[109, 39],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[109, 98],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[109, 104],
            substring_i: -1,
            result: 10,
        },
        Among {
            s: &[110, 45],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[110, 100],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[110, 103],
            substring_i: -1,
            result: 7,
        },
        Among {
            s: &[112, 104],
            substring_i: -1,
            result: 8,
        },
        Among {
            s: &[115, 104],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[116, 45],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[116, 104],
            substring_i: -1,
            result: 9,
        },
        Among {
            s: &[116, 115],
            substring_i: -1,
            result: 3,
        },
    ];

    const A_1: &[Among] = &[
        Among {
            s: &[0x00ED, 111, 99, 104, 116, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 0x00ED, 111, 99, 104, 116, 97],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[105, 114, 101],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[97, 105, 114, 101],
            substring_i: 2,
            result: 2,
        },
        Among {
            s: &[97, 98, 104],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 97, 98, 104],
            substring_i: 4,
            result: 1,
        },
        Among {
            s: &[105, 98, 104],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 105, 98, 104],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[97, 109, 104],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 97, 109, 104],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[105, 109, 104],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 105, 109, 104],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x00ED, 111, 99, 104, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 0x00ED, 111, 99, 104, 116],
            substring_i: 12,
            result: 1,
        },
        Among {
            s: &[105, 114, 0x00ED],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[97, 105, 114, 0x00ED],
            substring_i: 14,
            result: 2,
        },
    ];

    const A_2: &[Among] = &[
        Among {
            s: &[0x00F3, 105, 100, 101, 97, 99, 104, 97],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[112, 97, 116, 97, 99, 104, 97],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[97, 99, 104, 116, 97],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 99, 97, 99, 104, 116, 97],
            substring_i: 2,
            result: 2,
        },
        Among {
            s: &[101, 97, 99, 104, 116, 97],
            substring_i: 2,
            result: 1,
        },
        Among {
            s: &[103, 114, 97, 102, 97, 0x00ED, 111, 99, 104, 116, 97],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[112, 97, 105, 116, 101],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[97, 99, 104],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 97, 99, 104],
            substring_i: 7,
            result: 1,
        },
        Among {
            s: &[0x00F3, 105, 100, 101, 97, 99, 104],
            substring_i: 8,
            result: 6,
        },
        Among {
            s: &[103, 105, 110, 101, 97, 99, 104],
            substring_i: 8,
            result: 3,
        },
        Among {
            s: &[112, 97, 116, 97, 99, 104],
            substring_i: 7,
            result: 5,
        },
        Among {
            s: &[103, 114, 97, 102, 97, 0x00ED, 111, 99, 104],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[112, 97, 116, 97, 105, 103, 104],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x00F3, 105, 100, 105, 103, 104],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[97, 99, 104, 116, 0x00FA, 105, 108],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[101, 97, 99, 104, 116, 0x00FA, 105, 108],
            substring_i: 15,
            result: 1,
        },
        Among {
            s: &[103, 105, 110, 101, 97, 115],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[103, 105, 110, 105, 115],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[97, 99, 104, 116],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 114, 99, 97, 99, 104, 116],
            substring_i: 19,
            result: 2,
        },
        Among {
            s: &[101, 97, 99, 104, 116],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[103, 114, 97, 102, 97, 0x00ED, 111, 99, 104, 116],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[97, 114, 99, 97, 99, 104, 116, 97, 0x00ED],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[103, 114, 97, 102, 97, 0x00ED, 111, 99, 104, 116, 97, 0x00ED],
            substring_i: -1,
            result: 4,
        },
    ];

    const A_3: &[Among] = &[
        Among {
            s: &[105, 109, 105, 100],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 105, 109, 105, 100],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x00ED, 109, 105, 100],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[97, 0x00ED, 109, 105, 100],
            substring_i: 2,
            result: 1,
        },
        Among {
            s: &[97, 100, 104],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[101, 97, 100, 104],
            substring_i: 4,
            result: 2,
        },
        Among {
            s: &[102, 97, 105, 100, 104],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[102, 105, 100, 104],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 105, 108],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[97, 105, 110],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[116, 101, 97, 114],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[116, 97, 114],
            substring_i: -1,
            result: 2,
        },
    ];

    const G_V: &[u8] = &[
        17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 17, 4, 2,
    ];

    struct State {
        env: Env,
        i_p2: usize,
        i_p1: usize,
        i_pv: usize,
    }

    impl State {
        fn r_mark_regions(&mut self) -> bool {
            self.i_pv = self.env.limit;
            self.i_p1 = self.env.limit;
            self.i_p2 = self.env.limit;
            let mut v_1 = self.env.cursor;
            'lab0: {
                'golab1: loop {
                    'lab2: {
                        if !(self.env.in_grouping(G_V, 97, 250)) {
                            break 'lab2;
                        }
                        break 'golab1;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab0;
                    }
                    self.env.cursor += 1;
                }
                self.i_pv = self.env.cursor;
            }
            self.env.cursor = v_1;
            let mut v_3 = self.env.cursor;
            'lab3: {
                'golab4: loop {
                    'lab5: {
                        if !(self.env.in_grouping(G_V, 97, 250)) {
                            break 'lab5;
                        }
                        break 'golab4;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab3;
                    }
                    self.env.cursor += 1;
                }
                'golab6: loop {
                    'lab7: {
                        if !(self.env.out_grouping(G_V, 97, 250)) {
                            break 'lab7;
                        }
                        break 'golab6;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab3;
                    }
                    self.env.cursor += 1;
                }
                self.i_p1 = self.env.cursor;
                'golab8: loop {
                    'lab9: {
                        if !(self.env.in_grouping(G_V, 97, 250)) {
                            break 'lab9;
                        }
                        break 'golab8;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab3;
                    }
                    self.env.cursor += 1;
                }
                'golab10: loop {
                    'lab11: {
                        if !(self.env.out_grouping(G_V, 97, 250)) {
                            break 'lab11;
                        }
                        break 'golab10;
                    }
                    if self.env.cursor >= self.env.limit {
                        break 'lab3;
                    }
                    self.env.cursor += 1;
                }
                self.i_p2 = self.env.cursor;
            }
            self.env.cursor = v_3;
            return true;
        }

        fn r_initial_morph(&mut self) -> bool {
            let mut among_var;
            self.env.bra = self.env.cursor;
            among_var = self.env.find_among(A_0);
            if among_var == 0 {
                return false;
            }
            self.env.ket = self.env.cursor;
            match among_var {
                1 => {
                    self.env.slice_del();
                }
                2 => {
                    self.env.slice_from("f");
                }
                3 => {
                    self.env.slice_from("s");
                }
                4 => {
                    self.env.slice_from("b");
                }
                5 => {
                    self.env.slice_from("c");
                }
                6 => {
                    self.env.slice_from("d");
                }
                7 => {
                    self.env.slice_from("g");
                }
                8 => {
                    self.env.slice_from("p");
                }
                9 => {
                    self.env.slice_from("t");
                }
                10 => {
                    self.env.slice_from("m");
                }
                _ => {}
            }
            return true;
        }

        fn r_RV(&mut self) -> bool {
            if !(self.i_pv <= self.env.cursor) {
                return false;
            }
            return true;
        }

        fn r_R1(&mut self) -> bool {
            if !(self.i_p1 <= self.env.cursor) {
                return false;
            }
            return true;
        }

        fn r_R2(&mut self) -> bool {
            if !(self.i_p2 <= self.env.cursor) {
                return false;
            }
            return true;
        }

        fn r_noun_sfx(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_1);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            match among_var {
                1 => {
                    if !self.r_R1() {
                        return false;
                    }
                    self.env.slice_del();
                }
                2 => {
                    if !self.r_R2() {
                        return false;
                    }
                    self.env.slice_del();
                }
                _ => {}
            }
            return true;
        }

        fn r_deriv(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_2);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            match among_var {
                1 => {
                    if !self.r_R2() {
                        return false;
                    }
                    self.env.slice_del();
                }
                2 => {
                    self.env.slice_from("arc");
                }
                3 => {
                    self.env.slice_from("gin");
                }
                4 => {
                    self.env.slice_from("graf");
                }
                5 => {
                    self.env.slice_from("paite");
                }
                6 => {
                    self.env.slice_from("óid");
                }
                _ => {}
            }
            return true;
        }

        fn r_verb_sfx(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_3);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            match among_var {
                1 => {
                    if !self.r_RV() {
                        return false;
                    }
                    self.env.slice_del();
                }
                2 => {
                    if !self.r_R1() {
                        return false;
                    }
                    self.env.slice_del();
                }
                _ => {}
            }
            return true;
        }

        fn stem(&mut self) -> bool {
            let mut v_1 = self.env.cursor;
            self.r_initial_morph();
            self.env.cursor = v_1;
            self.r_mark_regions();
            self.env.limit_backward = self.env.cursor;
            self.env.cursor = self.env.limit;
            let mut v_3 = self.env.limit - self.env.cursor;
            self.r_noun_sfx();
            self.env.cursor = self.env.limit - v_3;
            let mut v_4 = self.env.limit - self.env.cursor;
            self.r_deriv();
            self.env.cursor = self.env.limit - v_4;
            let mut v_5 = self.env.limit - self.env.cursor;
            self.r_verb_sfx();
            self.env.cursor = self.env.limit - v_5;
            self.env.cursor = self.env.limit_backward;
            return true;
        }
    }

    pub(super) fn stem(word: &str) -> String {
        let mut st = State {
            env: Env::new(word),
            i_p2: 0,
            i_p1: 0,
            i_pv: 0,
        };
        st.stem();
        st.env.into_string()
    }
}
