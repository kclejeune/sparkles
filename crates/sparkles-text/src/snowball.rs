//! Snowball 2.0.0 stemmers ported from Lucene 9.11.1 (`org.tartarus.snowball.ext.*`,
//! BSD-3-Clause / Apache-2.0) operating directly on UTF-16 code units to match Lucene's
//! Java `char[]` indexing: Armenian, Basque, Catalan, Danish, Finnish, Hungarian, Irish,
//! Norwegian, Romanian, and Turkish.
#![allow(
    dead_code,
    non_snake_case,
    unused_comparisons,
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

struct AmongCb {
    s: &'static [u16],
    substring_i: i32,
    result: i32,
    method: u8,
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
            ket: 0,
        }
    }

    fn into_string(self) -> String {
        String::from_utf16_lossy(&self.current[..self.limit])
    }

    fn in_grouping(&mut self, s: &[u16], min: u16, max: u16) -> bool {
        if self.cursor >= self.limit {
            return false;
        }
        let mut ch = self.current[self.cursor];
        if ch > max || ch < min {
            return false;
        }
        ch -= min;
        if (s[(ch >> 3) as usize] & (0x1 << (ch & 0x7))) == 0 {
            return false;
        }
        self.cursor += 1;
        true
    }

    fn in_grouping_b(&mut self, s: &[u16], min: u16, max: u16) -> bool {
        if self.cursor <= self.limit_backward {
            return false;
        }
        let mut ch = self.current[self.cursor - 1];
        if ch > max || ch < min {
            return false;
        }
        ch -= min;
        if (s[(ch >> 3) as usize] & (0x1 << (ch & 0x7))) == 0 {
            return false;
        }
        self.cursor -= 1;
        true
    }

    fn out_grouping(&mut self, s: &[u16], min: u16, max: u16) -> bool {
        if self.cursor >= self.limit {
            return false;
        }
        let mut ch = self.current[self.cursor];
        if ch > max || ch < min {
            self.cursor += 1;
            return true;
        }
        ch -= min;
        if (s[(ch >> 3) as usize] & (0x1 << (ch & 0x7))) == 0 {
            self.cursor += 1;
            return true;
        }
        false
    }

    fn out_grouping_b(&mut self, s: &[u16], min: u16, max: u16) -> bool {
        if self.cursor <= self.limit_backward {
            return false;
        }
        let mut ch = self.current[self.cursor - 1];
        if ch > max || ch < min {
            self.cursor -= 1;
            return true;
        }
        ch -= min;
        if (s[(ch >> 3) as usize] & (0x1 << (ch & 0x7))) == 0 {
            self.cursor -= 1;
            return true;
        }
        false
    }

    fn eq_s(&mut self, s: &str) -> bool {
        let units: Vec<u16> = s.encode_utf16().collect();
        if self.limit - self.cursor < units.len() {
            return false;
        }
        if self.current[self.cursor..self.cursor + units.len()] != units[..] {
            return false;
        }
        self.cursor += units.len();
        true
    }

    fn eq_s_b_slice(&mut self, units: &[u16]) -> bool {
        if self.cursor - self.limit_backward < units.len() {
            return false;
        }
        if self.current[self.cursor - units.len()..self.cursor] != units[..] {
            return false;
        }
        self.cursor -= units.len();
        true
    }

    fn eq_s_b(&mut self, s: &str) -> bool {
        let units: Vec<u16> = s.encode_utf16().collect();
        self.eq_s_b_slice(&units)
    }

    fn find_among(&mut self, v: &[Among]) -> i32 {
        let mut i: usize = 0;
        let mut j: usize = v.len();
        let c = self.cursor;
        let l = self.limit;
        let mut common_i: usize = 0;
        let mut common_j: usize = 0;
        let mut first_key_inspected = false;
        loop {
            let k = i + ((j - i) >> 1);
            let mut diff: i32 = 0;
            let mut common = common_i.min(common_j);
            let w = &v[k];
            for i2 in common..w.s.len() {
                if c + common == l {
                    diff = -1;
                    break;
                }
                diff = self.current[c + common] as i32 - w.s[i2] as i32;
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
        loop {
            let w = &v[i];
            if common_i >= w.s.len() {
                self.cursor = c + w.s.len();
                return w.result;
            }
            if w.substring_i < 0 {
                return 0;
            }
            i = w.substring_i as usize;
        }
    }

    fn find_among_b(&mut self, v: &[Among]) -> i32 {
        let mut i: usize = 0;
        let mut j: usize = v.len();
        let c = self.cursor;
        let lb = self.limit_backward;
        let mut common_i: usize = 0;
        let mut common_j: usize = 0;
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
        loop {
            let w = &v[i];
            if common_i >= w.s.len() {
                self.cursor = c - w.s.len();
                return w.result;
            }
            if w.substring_i < 0 {
                return 0;
            }
            i = w.substring_i as usize;
        }
    }

    fn replace_s(&mut self, c_bra: usize, c_ket: usize, s: &str) -> isize {
        let units: Vec<u16> = s.encode_utf16().collect();
        let adjustment = units.len() as isize - (c_ket as isize - c_bra as isize);
        self.current.splice(c_bra..c_ket, units);
        self.limit = (self.limit as isize + adjustment) as usize;
        if self.cursor >= c_ket {
            self.cursor = (self.cursor as isize + adjustment) as usize;
        } else if self.cursor > c_bra {
            self.cursor = c_bra;
        }
        adjustment
    }

    fn insert(&mut self, c_bra: usize, c_ket: usize, s: &str) {
        let adjustment = self.replace_s(c_bra, c_ket, s);
        if c_bra <= self.bra {
            self.bra = (self.bra as isize + adjustment) as usize;
        }
        if c_bra <= self.ket {
            self.ket = (self.ket as isize + adjustment) as usize;
        }
    }

    fn slice_from(&mut self, s: &str) {
        self.replace_s(self.bra, self.ket, s);
    }

    fn slice_del(&mut self) {
        self.replace_s(self.bra, self.ket, "");
    }

    fn slice_to(&self) -> Vec<u16> {
        self.current[self.bra..self.ket].to_vec()
    }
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
    const G_V: &[u16] = &[209, 4, 128, 0, 18];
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
            s: &[0x0069, 0x0064, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x0069, 0x0064, 0x0065, 0x0061],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x0064, 0x0065, 0x0061],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x0070, 0x0069, 0x0064, 0x0065, 0x0061],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0075, 0x006E, 0x0064, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x006C, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0069, 0x006C, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x0069, 0x006C, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0075, 0x006E, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0075, 0x006E, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x0067, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006C, 0x0064, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x006C, 0x0064, 0x0069, 0x0061],
            substring_i: 12,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0072, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0072, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x006B, 0x0061],
            substring_i: 17,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0065, 0x006E, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0070, 0x0065, 0x006E, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x006E, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x007A, 0x0069, 0x006E, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0065, 0x007A, 0x0069, 0x006E, 0x0061],
            substring_i: 23,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0075, 0x006E, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0075, 0x006E, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x007A, 0x0075, 0x006E, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x0065, 0x0072, 0x0061],
            substring_i: 28,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0061, 0x0062, 0x0065, 0x0072, 0x0061],
            substring_i: 29,
            result: 4,
        },
        Among {
            s: &[0x006B, 0x0065, 0x0072, 0x0061],
            substring_i: 28,
            result: 1,
        },
        Among {
            s: &[0x0070, 0x0065, 0x0072, 0x0061],
            substring_i: 28,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0072, 0x0072, 0x0061],
            substring_i: 33,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0075, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0075, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0075, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0065, 0x0074, 0x0061],
            substring_i: 39,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0069, 0x006C, 0x0075, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x007A, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0072, 0x0065, 0x007A, 0x0061],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0069, 0x0074, 0x007A, 0x0061],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0069, 0x0074, 0x007A, 0x0061],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0075, 0x006E, 0x0074, 0x007A, 0x0061],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0064, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x0069, 0x0064, 0x0065],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x0064, 0x0065],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[0x0070, 0x0069, 0x0064, 0x0065],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0075, 0x006E, 0x0064, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x006B, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0065, 0x006B, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x006C, 0x0065],
            substring_i: 55,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0069, 0x006C, 0x0065],
            substring_i: 55,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x0069, 0x006C, 0x0065],
            substring_i: 55,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0075, 0x006E, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0075, 0x006E, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x007A, 0x0065],
            substring_i: 61,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006C, 0x0064, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x006C, 0x0064, 0x0069],
            substring_i: 64,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0072, 0x0069],
            substring_i: 67,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0061, 0x0072, 0x0069],
            substring_i: 67,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0072, 0x0069],
            substring_i: 67,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0061, 0x0072, 0x0069],
            substring_i: 70,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0072, 0x0072, 0x0069],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0072, 0x0072, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0061, 0x007A, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0072, 0x0061, 0x007A, 0x0069],
            substring_i: 74,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0061, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0072, 0x0065, 0x0061, 0x006E],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0061, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0073, 0x0065, 0x0064, 0x0065, 0x006E],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x006D, 0x0065, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0070, 0x0065, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0072, 0x0065, 0x006B, 0x0069, 0x006E],
            substring_i: 84,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x007A, 0x0069, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0065, 0x007A, 0x0069, 0x006E],
            substring_i: 86,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0075, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x007A, 0x0075, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0067, 0x006F],
            substring_i: 90,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0069, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0061, 0x006B, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0072],
            substring_i: 94,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0069, 0x006C, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0075],
            substring_i: 99,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006C, 0x0064, 0x0061, 0x0074, 0x0075],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0074, 0x0075],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x0061, 0x0064, 0x0069, 0x0074, 0x0075],
            substring_i: 99,
            result: 5,
        },
        Among {
            s: &[0x0065, 0x007A],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0072, 0x0065, 0x007A],
            substring_i: 104,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0065, 0x007A],
            substring_i: 104,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0069, 0x0074, 0x007A],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0069, 0x0074, 0x007A],
            substring_i: -1,
            result: 1,
        },
    ];
    const A_1: &[Among] = &[
        Among {
            s: &[0x0061, 0x0064, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0064, 0x0061],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0064, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0065, 0x006E, 0x0064, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0062, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0062, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006C, 0x0064, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x006C, 0x0064, 0x0065, 0x0061],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x006C, 0x0064, 0x0065, 0x0061],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072, 0x0064, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0061, 0x006C, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x006C, 0x0065, 0x0061],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0069, 0x006C, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006D, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0075, 0x006D, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0065, 0x0061],
            substring_i: 15,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0069, 0x006F, 0x006E, 0x0065, 0x0061],
            substring_i: 15,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x006E, 0x0065, 0x0061],
            substring_i: 15,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0075, 0x006E, 0x0065, 0x0061],
            substring_i: 18,
            result: 1,
        },
        Among {
            s: &[0x0070, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0075, 0x0072, 0x0072, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0074, 0x0065, 0x0061],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0074, 0x0065, 0x0061],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073, 0x0074, 0x0065, 0x0061],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0078, 0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0067, 0x0061],
            substring_i: 27,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006C, 0x0064, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x006C, 0x0064, 0x0069, 0x0061],
            substring_i: 30,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0061, 0x006E, 0x0064, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0065, 0x006E, 0x0064, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0065, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0067, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0065, 0x0067, 0x0069, 0x0061],
            substring_i: 35,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0065, 0x0067, 0x0069, 0x0061],
            substring_i: 35,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x0061, 0x0068, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0068, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x006F, 0x006B, 0x0069, 0x0061],
            substring_i: 40,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0069, 0x0061],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0072, 0x0069, 0x0061],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0061, 0x0072, 0x0069, 0x0061],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0072, 0x0069, 0x0061],
            substring_i: 44,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0065, 0x0072, 0x0069, 0x0061],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0065, 0x0072, 0x0069, 0x0061],
            substring_i: 48,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0072, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x006C, 0x0061, 0x0072, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x0072, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x007A, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x0069, 0x007A, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x006E, 0x0074, 0x007A, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x006F, 0x006B, 0x0061],
            substring_i: 60,
            result: 3,
        },
        Among {
            s: &[0x0061, 0x0075, 0x0072, 0x006B, 0x0061],
            substring_i: 60,
            result: 10,
        },
        Among {
            s: &[0x0073, 0x006B, 0x0061],
            substring_i: 60,
            result: 1,
        },
        Among {
            s: &[0x0078, 0x006B, 0x0061],
            substring_i: 60,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x006B, 0x0061],
            substring_i: 60,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0069, 0x0062, 0x0065, 0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0065, 0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0069, 0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x006B, 0x0069, 0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0069, 0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x006E, 0x0061],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0061],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0072, 0x0072, 0x0065, 0x006E, 0x0061],
            substring_i: 74,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0065, 0x0072, 0x0072, 0x0065, 0x006E, 0x0061],
            substring_i: 74,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0072, 0x0072, 0x0065, 0x006E, 0x0061],
            substring_i: 74,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0061, 0x0069, 0x006E, 0x0061],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x0069, 0x006E, 0x0061],
            substring_i: 78,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x006E, 0x0061],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0069, 0x006E, 0x0061],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0072, 0x006E, 0x0061],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x006E, 0x0061],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x006E, 0x0061],
            substring_i: 83,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0075, 0x006E, 0x0061],
            substring_i: 83,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0073, 0x0075, 0x006E, 0x0061],
            substring_i: 85,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x006E, 0x0064, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x006E, 0x0064, 0x006F, 0x0061],
            substring_i: 87,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x0067, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0069, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x006B, 0x006F, 0x0061],
            substring_i: 91,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x006B, 0x006F, 0x0061],
            substring_i: 91,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0069, 0x006E, 0x006F, 0x0061],
            substring_i: 94,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0072, 0x006F, 0x0061],
            substring_i: 96,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0061, 0x0072, 0x006F, 0x0061],
            substring_i: 96,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0074, 0x006F, 0x0061],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0074, 0x006F, 0x0061],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0078, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00F1, 0x006F, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0061],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0061, 0x0072, 0x0061],
            substring_i: 109,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0069, 0x0061, 0x0072, 0x0061],
            substring_i: 109,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0069, 0x0061, 0x0072, 0x0061],
            substring_i: 109,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0072, 0x0061],
            substring_i: 109,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0061, 0x0072, 0x0061],
            substring_i: 113,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x0072, 0x0061],
            substring_i: 109,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x0065, 0x0072, 0x0061],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0065, 0x0072, 0x0061],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[0x0070, 0x0065, 0x0072, 0x0061],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072, 0x0061],
            substring_i: 108,
            result: 2,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x0072, 0x0072, 0x0061],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0072, 0x0072, 0x0061],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0072, 0x0061],
            substring_i: 108,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073, 0x0061],
            substring_i: 123,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0061],
            substring_i: 125,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0065, 0x0074, 0x0061],
            substring_i: 126,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0074, 0x0061],
            substring_i: 125,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0065, 0x006E, 0x0064, 0x0075, 0x0061],
            substring_i: 129,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072, 0x0064, 0x0075, 0x0061],
            substring_i: 129,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0065, 0x006B, 0x0075, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x0075, 0x0072, 0x0075, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x0072, 0x0075, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0073, 0x0075, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0075, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0065, 0x006E, 0x0074, 0x0075, 0x0061],
            substring_i: 136,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0074, 0x0075, 0x0061],
            substring_i: 136,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0078, 0x0075, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0075, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0075, 0x0061],
            substring_i: 140,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x007A, 0x0061],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x006F, 0x007A, 0x0061],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061],
            substring_i: 142,
            result: 2,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0069, 0x0074, 0x007A, 0x0061],
            substring_i: 145,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0074, 0x007A, 0x0061],
            substring_i: 145,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0069, 0x006E, 0x0074, 0x007A, 0x0061],
            substring_i: 145,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x006E, 0x0074, 0x007A, 0x0061],
            substring_i: 145,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0075, 0x006E, 0x0074, 0x007A, 0x0061],
            substring_i: 145,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0062, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0062, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x0064, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006C, 0x0064, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x006C, 0x0064, 0x0065],
            substring_i: 154,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x006C, 0x0064, 0x0065],
            substring_i: 154,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072, 0x0064, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0061, 0x006C, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x006C, 0x0065],
            substring_i: 159,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0069, 0x006C, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006D, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0075, 0x006D, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0069, 0x006F, 0x006E, 0x0065],
            substring_i: 164,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x006E, 0x0065],
            substring_i: 164,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0075, 0x006E, 0x0065],
            substring_i: 166,
            result: 1,
        },
        Among {
            s: &[0x0070, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0075, 0x0072, 0x0072, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0074, 0x0065],
            substring_i: 170,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0074, 0x0065],
            substring_i: 170,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073, 0x0074, 0x0065],
            substring_i: 170,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0078, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006C, 0x0064, 0x0069],
            substring_i: 176,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x006C, 0x0064, 0x0069],
            substring_i: 177,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0065, 0x006C, 0x0064, 0x0069],
            substring_i: 176,
            result: 8,
        },
        Among {
            s: &[0x0068, 0x0061, 0x006E, 0x0064, 0x0069],
            substring_i: 176,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0065, 0x006E, 0x0064, 0x0069],
            substring_i: 176,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0065, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0067, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0065, 0x0067, 0x0069],
            substring_i: 183,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0065, 0x0067, 0x0069],
            substring_i: 183,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x0061, 0x0068, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0068, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x006F, 0x006B, 0x0069],
            substring_i: 188,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x006F, 0x0069],
            substring_i: 190,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0069],
            substring_i: 190,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0072, 0x0069],
            substring_i: 193,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0061, 0x0072, 0x0069],
            substring_i: 193,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0072, 0x0069],
            substring_i: 193,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0072, 0x0072, 0x0069],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x006C, 0x0061, 0x0072, 0x0072, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x0072, 0x0072, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x0072, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x006E, 0x0074, 0x007A, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00F1, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0072, 0x0069, 0x006B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0069, 0x0062, 0x0065, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x0069, 0x006C],
            substring_i: 209,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0061, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0061, 0x006E],
            substring_i: 212,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0072, 0x0065, 0x006E],
            substring_i: 214,
            result: 2,
        },
        Among {
            s: &[0x0067, 0x0061, 0x0072, 0x0072, 0x0065, 0x006E],
            substring_i: 215,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0065, 0x0072, 0x0072, 0x0065, 0x006E],
            substring_i: 215,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0072, 0x0072, 0x0065, 0x006E],
            substring_i: 215,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0065, 0x006E],
            substring_i: 214,
            result: 4,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0065, 0x006E],
            substring_i: 214,
            result: 4,
        },
        Among {
            s: &[0x007A, 0x0061, 0x0069, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x0069, 0x006E],
            substring_i: 221,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0069, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0075, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0073, 0x0075, 0x006E],
            substring_i: 226,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069, 0x007A, 0x0075, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x006E, 0x0064, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x006E, 0x0064, 0x006F],
            substring_i: 229,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x0067, 0x006F],
            substring_i: 231,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0069, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0072, 0x0061, 0x006B, 0x006F],
            substring_i: 234,
            result: 5,
        },
        Among {
            s: &[0x0074, 0x0061, 0x006B, 0x006F],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0061, 0x006B, 0x006F],
            substring_i: 236,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006B, 0x006F],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0072, 0x0069, 0x006B, 0x006F],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x006B, 0x006F],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0075, 0x006B, 0x006F],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[
                0x006D, 0x0069, 0x006E, 0x0075, 0x0074, 0x0075, 0x006B, 0x006F,
            ],
            substring_i: 241,
            result: 6,
        },
        Among {
            s: &[0x007A, 0x006B, 0x006F],
            substring_i: 234,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0069, 0x006E, 0x006F],
            substring_i: 244,
            result: 1,
        },
        Among {
            s: &[0x0072, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x006F],
            substring_i: 246,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0067, 0x0061, 0x0072, 0x006F],
            substring_i: 247,
            result: 9,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0072, 0x006F],
            substring_i: 247,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0061, 0x0072, 0x006F],
            substring_i: 247,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x006F],
            substring_i: 246,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0069, 0x0072, 0x006F],
            substring_i: 246,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072, 0x006F],
            substring_i: 246,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0074, 0x006F],
            substring_i: 255,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0074, 0x006F],
            substring_i: 255,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0078, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0069, 0x006E, 0x0074, 0x007A, 0x006F],
            substring_i: 259,
            result: 1,
        },
        Among {
            s: &[0x00F1, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0070],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0061, 0x0072],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x0065, 0x0068, 0x0061, 0x0072],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0065, 0x0068, 0x0061, 0x0072],
            substring_i: 263,
            result: 7,
        },
        Among {
            s: &[0x006C, 0x0069, 0x0061, 0x0072],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0069, 0x0061, 0x0072],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0072],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x0072],
            substring_i: 263,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0072],
            substring_i: 271,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0065, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0065, 0x006E, 0x0064, 0x0075],
            substring_i: 275,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072, 0x0064, 0x0075],
            substring_i: 275,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0065, 0x006B, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x0075, 0x0072, 0x0075],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0064, 0x0075, 0x0072, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0073, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0074, 0x0075],
            substring_i: 282,
            result: 4,
        },
        Among {
            s: &[0x006D, 0x0065, 0x006E, 0x0074, 0x0075],
            substring_i: 282,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0074, 0x0075],
            substring_i: 282,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0078, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0075],
            substring_i: 287,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0069, 0x006E, 0x0074, 0x007A, 0x0075],
            substring_i: 288,
            result: 1,
        },
        Among {
            s: &[0x007A],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x007A],
            substring_i: 290,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x006F, 0x007A],
            substring_i: 290,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A],
            substring_i: 290,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0069, 0x0074, 0x007A],
            substring_i: 293,
            result: 1,
        },
    ];
    const A_2: &[Among] = &[
        Among {
            s: &[0x007A, 0x006C, 0x0065, 0x0061],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x006B, 0x0065, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0061, 0x0064, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0064, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0061, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0061, 0x006E, 0x0069, 0x006B],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x0072, 0x0069, 0x006B],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0061, 0x0072, 0x0069, 0x006B],
            substring_i: 12,
            result: 1,
        },
        Among {
            s: &[0x007A, 0x0074, 0x0069, 0x006B],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0072, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x006F],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x006F],
            substring_i: -1,
            result: 1,
        },
    ];
    const G_V: &[u16] = &[17, 65, 16];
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
            'wloop0: loop {
                let mut v_2 = self.env.limit - self.env.cursor;
                'lab0: {
                    if !self.r_aditzak() {
                        break 'lab0;
                    }
                    continue 'wloop0;
                }
                self.env.cursor = self.env.limit - v_2;
                break 'wloop0;
            }
            'wloop1: loop {
                let mut v_3 = self.env.limit - self.env.cursor;
                'lab1: {
                    if !self.r_izenak() {
                        break 'lab1;
                    }
                    continue 'wloop1;
                }
                self.env.cursor = self.env.limit - v_3;
                break 'wloop1;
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
            s: &[0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x002D, 0x006C, 0x0061],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x006C, 0x0061],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x002D, 0x006D, 0x0065],
            substring_i: 4,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x002D, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0027, 0x0068, 0x0069],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x002D, 0x006C, 0x0069],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x0027, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0027, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x002D, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0027, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x002D, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0027, 0x0068, 0x006F],
            substring_i: 17,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x006C, 0x006F],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x0027, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0061, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x006C, 0x0061, 0x0073],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x002D, 0x006C, 0x0065, 0x0073],
            substring_i: 24,
            result: 1,
        },
        Among {
            s: &[0x0027, 0x006C, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x002D, 0x006C, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0027, 0x006E, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x002D, 0x006E, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x006C, 0x006F, 0x0073],
            substring_i: 31,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x002D, 0x006E, 0x006F, 0x0073],
            substring_i: 33,
            result: 1,
        },
        Among {
            s: &[0x0076, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x002D, 0x0075, 0x0073],
            substring_i: 36,
            result: 1,
        },
        Among {
            s: &[0x0027, 0x0074],
            substring_i: -1,
            result: 1,
        },
    ];
    const A_2: &[Among] = &[
        Among {
            s: &[0x0069, 0x0063, 0x0061],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x006C, 0x00F3, 0x0067, 0x0069, 0x0063, 0x0061],
            substring_i: 0,
            result: 3,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0063, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x0061],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0063, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0063, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E8, 0x006E, 0x0063, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0063, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x006F, 0x0067, 0x0069, 0x0061],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x006E, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0069, 0x006E, 0x0069, 0x0061],
            substring_i: 9,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x00F2, 0x0072, 0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006C, 0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006C, 0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0076, 0x006F, 0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006D, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0073, 0x0073, 0x0069, 0x006D, 0x0061],
            substring_i: 17,
            result: 1,
        },
        Among {
            s: &[
                0x0071, 0x0075, 0x00ED, 0x0073, 0x0073, 0x0069, 0x006D, 0x0061,
            ],
            substring_i: 18,
            result: 5,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006E, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0066, 0x0065, 0x0072, 0x0061],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x006F, 0x0072, 0x0061],
            substring_i: 24,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x006F, 0x0072, 0x0061],
            substring_i: 25,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x0075, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0073, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0073, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0073, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0061, 0x006C, 0x0069, 0x0073, 0x0074, 0x0061],
            substring_i: 36,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006F, 0x006E, 0x0069, 0x0073, 0x0074, 0x0061],
            substring_i: 36,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0069, 0x0076, 0x0061],
            substring_i: 39,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x00E7, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x006F, 0x0067, 0x00ED, 0x0061],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x0063],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x00ED, 0x0073, 0x0074, 0x0069, 0x0063],
            substring_i: 43,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0063],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0063],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0067, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x006C, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0062, 0x006C, 0x0065],
            substring_i: 49,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0062, 0x006C, 0x0065],
            substring_i: 49,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x006D, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0061, 0x006C, 0x0069, 0x0073, 0x006D, 0x0065],
            substring_i: 52,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006F, 0x006E, 0x0069, 0x0073, 0x006D, 0x0065],
            substring_i: 52,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0069, 0x0073, 0x006D, 0x0065],
            substring_i: 52,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069, 0x0072, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0063, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x006F, 0x0067, 0x0069],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x006F, 0x0072, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006C, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006C, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0076, 0x006F, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0061, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0073, 0x0065, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EC, 0x0073, 0x0073, 0x0065, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0073, 0x0073, 0x0065, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0073, 0x0073, 0x0069, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0071, 0x0075, 0x00ED, 0x0073, 0x0073, 0x0069, 0x006D],
            substring_i: 73,
            result: 5,
        },
        Among {
            s: &[0x0061, 0x006D, 0x0065, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EC, 0x0073, 0x0073, 0x0069, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0066, 0x0069, 0x0063, 0x0061, 0x0072],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0067, 0x0061, 0x0072],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006A, 0x0061, 0x0072],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0061, 0x0072],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x007A, 0x0061, 0x0072],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[0x0066, 0x0065, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x006F, 0x0072],
            substring_i: 84,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x006F, 0x0072, 0x0061, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0073],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x006C, 0x00F3, 0x0067, 0x0069, 0x0063, 0x0073],
            substring_i: 88,
            result: 3,
        },
        Among {
            s: &[0x0075, 0x0064, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x0063, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x0065, 0x0073],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0063, 0x0069, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0063, 0x0069, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E8, 0x006E, 0x0063, 0x0069, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0063, 0x0069, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x006F, 0x0067, 0x0069, 0x0065, 0x0073],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x006E, 0x0069, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x006E, 0x0069, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0069, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0072, 0x0069, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x00F2, 0x0072, 0x0069, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x006C, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0062, 0x006C, 0x0065, 0x0073],
            substring_i: 103,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0062, 0x006C, 0x0065, 0x0073],
            substring_i: 103,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006D, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0073, 0x0073, 0x0069, 0x006D, 0x0065, 0x0073],
            substring_i: 106,
            result: 1,
        },
        Among {
            s: &[
                0x0071, 0x0075, 0x00ED, 0x0073, 0x0073, 0x0069, 0x006D, 0x0065, 0x0073,
            ],
            substring_i: 107,
            result: 5,
        },
        Among {
            s: &[0x0066, 0x006F, 0x0072, 0x006D, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x006D, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[
                0x0069, 0x0061, 0x006C, 0x0069, 0x0073, 0x006D, 0x0065, 0x0073,
            ],
            substring_i: 110,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006E, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x006F, 0x0072, 0x0065, 0x0073],
            substring_i: 114,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0064, 0x006F, 0x0072, 0x0065, 0x0073],
            substring_i: 115,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x0072, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0073, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0074, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0074, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0074, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[
                0x0069, 0x0061, 0x006C, 0x0069, 0x0073, 0x0074, 0x0065, 0x0073,
            ],
            substring_i: 124,
            result: 1,
        },
        Among {
            s: &[
                0x0069, 0x006F, 0x006E, 0x0069, 0x0073, 0x0074, 0x0065, 0x0073,
            ],
            substring_i: 124,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0071, 0x0075, 0x0065, 0x0073],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[
                0x006C, 0x00F3, 0x0067, 0x0069, 0x0071, 0x0075, 0x0065, 0x0073,
            ],
            substring_i: 127,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0069, 0x0076, 0x0065, 0x0073],
            substring_i: 129,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x006F, 0x0067, 0x00ED, 0x0065, 0x0073],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[
                0x0061, 0x006C, 0x006C, 0x0065, 0x006E, 0x0067, 0x00FC, 0x0065, 0x0073,
            ],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0063, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x006F, 0x0067, 0x0069, 0x0073],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x006F, 0x0072, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006C, 0x0073],
            substring_i: 138,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006C, 0x006C, 0x0073],
            substring_i: 138,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006D, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0073, 0x0073, 0x0069, 0x006D, 0x0073],
            substring_i: 141,
            result: 1,
        },
        Among {
            s: &[
                0x0071, 0x0075, 0x00ED, 0x0073, 0x0073, 0x0069, 0x006D, 0x0073,
            ],
            substring_i: 142,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x006F, 0x006E, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0063, 0x0069, 0x006F, 0x006E, 0x0073],
            substring_i: 144,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0063, 0x0069, 0x006F, 0x006E, 0x0073],
            substring_i: 145,
            result: 2,
        },
        Among {
            s: &[0x0065, 0x0073, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0073, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0073, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0072, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x006F, 0x0072, 0x0073],
            substring_i: 152,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x006F, 0x0072, 0x0073],
            substring_i: 153,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0064, 0x006F, 0x0072, 0x0073],
            substring_i: 153,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0061, 0x0074, 0x0073],
            substring_i: 156,
            result: 1,
        },
        Among {
            s: &[
                0x0062, 0x0069, 0x006C, 0x0069, 0x0074, 0x0061, 0x0074, 0x0073,
            ],
            substring_i: 157,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0069, 0x0074, 0x0061, 0x0074, 0x0073],
            substring_i: 157,
            result: 1,
        },
        Among {
            s: &[
                0x0061, 0x0074, 0x0069, 0x0076, 0x0069, 0x0074, 0x0061, 0x0074, 0x0073,
            ],
            substring_i: 159,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0074, 0x0061, 0x0074, 0x0073],
            substring_i: 156,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0074, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0074, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0065, 0x006E, 0x0074, 0x0073],
            substring_i: 164,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006D, 0x0065, 0x006E, 0x0074, 0x0073],
            substring_i: 165,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0074, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0074, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0075, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0072, 0x0069, 0x0075, 0x0073],
            substring_i: 169,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0069, 0x0075, 0x0073],
            substring_i: 169,
            result: 1,
        },
        Among {
            s: &[0x00E8, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x00ED, 0x0073],
            substring_i: 174,
            result: 1,
        },
        Among {
            s: &[0x00F3, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0061, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x0069, 0x006C, 0x0069, 0x0074, 0x0061, 0x0074],
            substring_i: 177,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0069, 0x0074, 0x0061, 0x0074],
            substring_i: 177,
            result: 1,
        },
        Among {
            s: &[
                0x0061, 0x0074, 0x0069, 0x0076, 0x0069, 0x0074, 0x0061, 0x0074,
            ],
            substring_i: 179,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0074, 0x0061, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x006E, 0x0074],
            substring_i: 184,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0065, 0x006E, 0x0074],
            substring_i: 184,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006D, 0x0065, 0x006E, 0x0074],
            substring_i: 186,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0061, 0x006D, 0x0065, 0x006E, 0x0074],
            substring_i: 187,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0073, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EC, 0x0073, 0x0073, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0073, 0x0073, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0072, 0x0069, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0073, 0x0073, 0x0069, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0069, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00F3],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x00F3],
            substring_i: 196,
            result: 1,
        },
        Among {
            s: &[0x0063, 0x0069, 0x00F3],
            substring_i: 197,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0063, 0x0069, 0x00F3],
            substring_i: 198,
            result: 1,
        },
    ];
    const A_3: &[Among] = &[
        Among {
            s: &[0x0061, 0x0062, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0063, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0063, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0073, 0x0063, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0064, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0064, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0064, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0069, 0x0061],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0069, 0x0061],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x006F, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0072, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0076, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0078, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x007A, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00ED, 0x0061],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x00ED, 0x0061],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00ED, 0x0061],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0063],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0073, 0x0063],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0072, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0072, 0x0065],
            substring_i: 30,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0073, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006E, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0071, 0x0075, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x0078, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x007A, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0072, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0072, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0073, 0x0073, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x0073, 0x0073, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0067, 0x0075, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0067, 0x0075, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0076, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0076, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0076, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00EC, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0065, 0x006D],
            substring_i: 42,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00ED, 0x0065, 0x006D],
            substring_i: 55,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00ED, 0x0065, 0x006D],
            substring_i: 55,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0073, 0x0069, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0073, 0x0069, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0073, 0x0069, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0073, 0x0073, 0x0069, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E8, 0x0073, 0x0073, 0x0069, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x0073, 0x0073, 0x0069, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0073, 0x0073, 0x0069, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0062, 0x0061, 0x006E],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0069, 0x0061, 0x006E],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0061, 0x006E],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0072, 0x0061, 0x006E],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0061, 0x006E],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0061, 0x006E],
            substring_i: 66,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00ED, 0x0061, 0x006E],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x00ED, 0x0061, 0x006E],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00ED, 0x0061, 0x006E],
            substring_i: 72,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0069, 0x0065, 0x006E],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0069, 0x0065, 0x006E],
            substring_i: 77,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0072, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0072, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0073, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0073, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0073, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0073, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x0073, 0x0073, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0073, 0x0073, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0071, 0x0075, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0071, 0x0075, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0073, 0x0071, 0x0075, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0076, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0078, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x0078, 0x0065, 0x006E],
            substring_i: 96,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0078, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0065, 0x006E],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006E, 0x0069, 0x006E],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0069, 0x006E],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0069, 0x006E],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0073, 0x0069, 0x006E],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0073, 0x0069, 0x006E],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0073, 0x0069, 0x006E],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0073, 0x0073, 0x0069, 0x006E],
            substring_i: 102,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0071, 0x0075, 0x0069, 0x006E],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x0078, 0x0069, 0x006E],
            substring_i: 100,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x006F, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0072, 0x006F, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00E1, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x00E1, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00E1, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x00EF, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0064, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0064, 0x006F],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x0065, 0x006E, 0x0064, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0078, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x0078, 0x006F],
            substring_i: 121,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0078, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x007A, 0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x007A, 0x0061, 0x0072],
            substring_i: 125,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x0078, 0x0065, 0x0072],
            substring_i: 127,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x006F, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0062, 0x0061, 0x0073],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x0061, 0x0073],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0064, 0x0061, 0x0073],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0061, 0x0073],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0072, 0x0061, 0x0073],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0061, 0x0073],
            substring_i: 131,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00ED, 0x0061, 0x0073],
            substring_i: 137,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x00ED, 0x0061, 0x0073],
            substring_i: 137,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00ED, 0x0061, 0x0073],
            substring_i: 137,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0064, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0064, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0064, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0064, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0067, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0069, 0x0065, 0x0073],
            substring_i: 148,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0069, 0x0065, 0x0073],
            substring_i: 148,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x006F, 0x0072, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0072, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0073, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0073, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0073, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0073, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0073, 0x0073, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0071, 0x0075, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0071, 0x0075, 0x0065, 0x0073],
            substring_i: 161,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0073, 0x0071, 0x0075, 0x0065, 0x0073],
            substring_i: 161,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0076, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0078, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x0078, 0x0065, 0x0073],
            substring_i: 165,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0078, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0065, 0x0073],
            substring_i: 142,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0062, 0x0061, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0061, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0072, 0x0061, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0061, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00ED, 0x0061, 0x0069, 0x0073],
            substring_i: 172,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x00ED, 0x0061, 0x0069, 0x0073],
            substring_i: 172,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00ED, 0x0061, 0x0069, 0x0073],
            substring_i: 172,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0065, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0073, 0x0065, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0074, 0x0065, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0074, 0x0065, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006E, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0069, 0x0073],
            substring_i: 181,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0073, 0x0069, 0x0073],
            substring_i: 181,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0073, 0x0069, 0x0073],
            substring_i: 181,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0073, 0x0069, 0x0073],
            substring_i: 181,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0073, 0x0073, 0x0069, 0x0073],
            substring_i: 181,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0071, 0x0075, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x0078, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x007A, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00E9, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x00E9, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00E9, 0x0069, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006D, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0064, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006D, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0062, 0x0061, 0x006D, 0x006F, 0x0073],
            substring_i: 197,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0072, 0x0061, 0x006D, 0x006F, 0x0073],
            substring_i: 197,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x00E9, 0x0072, 0x0061, 0x006D, 0x006F, 0x0073],
            substring_i: 197,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0061, 0x006D, 0x006F, 0x0073],
            substring_i: 197,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00ED, 0x0061, 0x006D, 0x006F, 0x0073],
            substring_i: 201,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x00ED, 0x0061, 0x006D, 0x006F, 0x0073],
            substring_i: 201,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00ED, 0x0061, 0x006D, 0x006F, 0x0073],
            substring_i: 201,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0065, 0x006D, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x006D, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0065, 0x006D, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0073, 0x0065, 0x006D, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x00E9, 0x0073, 0x0065, 0x006D, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006D, 0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x006F, 0x0072, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0061, 0x0073, 0x0073],
            substring_i: 212,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0074, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00E0, 0x0073],
            substring_i: 218,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00E0, 0x0073],
            substring_i: 218,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00E1, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x00E1, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00E1, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00E9, 0x0073],
            substring_i: 224,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x00EF, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006E, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0061, 0x0075],
            substring_i: 235,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006E, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0072, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0072, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0073, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0073, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x0073, 0x0073, 0x0065, 0x0075],
            substring_i: 244,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0073, 0x0073, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x0073, 0x0073, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0067, 0x0075, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0067, 0x0075, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0076, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0076, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x007A, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EC, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00EC, 0x0065, 0x0075],
            substring_i: 253,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00ED, 0x0065, 0x0075],
            substring_i: 255,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00ED, 0x0065, 0x0075],
            substring_i: 255,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0073, 0x0069, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0073, 0x0069, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E0, 0x0073, 0x0073, 0x0069, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E8, 0x0073, 0x0073, 0x0069, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x0073, 0x0073, 0x0069, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x0073, 0x0073, 0x0069, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0078],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x0078],
            substring_i: 265,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0078],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x007A],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x00E0],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00E0],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00E0],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x007A, 0x00E0],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00E1],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x00E1],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00E1],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00E8],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x00E9],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x00E9],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00E9],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00ED],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x00EF],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x00F3],
            substring_i: -1,
            result: 1,
        },
    ];
    const A_4: &[Among] = &[
        Among {
            s: &[0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[0x00EF, 0x0073],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0071, 0x0075],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x0074, 0x007A],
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
    const G_V: &[u16] = &[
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
            'wloop0: loop {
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
                    continue 'wloop0;
                }
                self.env.cursor = v_1;
                break 'wloop0;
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

mod danish {
    use super::{Among, Env};
    const A_0: &[Among] = &[
        Among {
            s: &[0x0068, 0x0065, 0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0068, 0x0065, 0x0064],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x0064, 0x0065],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0064, 0x0065],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x006E, 0x0064, 0x0065],
            substring_i: 5,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0065],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x006E, 0x0065],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0065, 0x0064, 0x0065, 0x006E],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x006E],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0065, 0x0064, 0x0065, 0x0072],
            substring_i: 13,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x0072],
            substring_i: 13,
            result: 1,
        },
        Among {
            s: &[0x0073],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0068, 0x0065, 0x0064, 0x0073],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0064, 0x0065, 0x0073],
            substring_i: 18,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x006E, 0x0064, 0x0065, 0x0073],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0065, 0x0073],
            substring_i: 18,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x006E, 0x0065, 0x0073],
            substring_i: 18,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x0073],
            substring_i: 18,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0073],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0065, 0x0064, 0x0065, 0x006E, 0x0073],
            substring_i: 24,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x006E, 0x0073],
            substring_i: 24,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0073],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0073],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x0074, 0x0073],
            substring_i: 28,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065, 0x0074],
            substring_i: 30,
            result: 1,
        },
    ];
    const A_1: &[Among] = &[
        Among {
            s: &[0x0067, 0x0064],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0074],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0067, 0x0074],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006B, 0x0074],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_2: &[Among] = &[
        Among {
            s: &[0x0069, 0x0067],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0069, 0x0067],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006C, 0x0069, 0x0067],
            substring_i: 1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006C, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x00F8, 0x0073, 0x0074],
            substring_i: -1,
            result: 2,
        },
    ];
    const G_C: &[u16] = &[119, 223, 119, 1];
    const G_V: &[u16] = &[
        17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 48, 0, 128,
    ];
    const G_S_ENDING: &[u16] = &[239, 254, 42, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 16];
    struct State {
        env: Env,
        i_x: usize,
        i_p1: usize,
        s_ch: Vec<u16>,
    }
    impl State {
        fn r_mark_regions(&mut self) -> bool {
            self.i_p1 = self.env.limit;
            let mut v_1 = self.env.cursor;
            {
                let mut c = self.env.cursor + 3;
                if 0 > c || c > self.env.limit {
                    return false;
                }
                self.env.cursor = c;
            }
            self.i_x = self.env.cursor;
            self.env.cursor = v_1;
            'golab0: loop {
                let mut v_2 = self.env.cursor;
                'lab1: {
                    if !(self.env.in_grouping(G_V, 97, 248)) {
                        break 'lab1;
                    }
                    self.env.cursor = v_2;
                    break 'golab0;
                }
                self.env.cursor = v_2;
                if self.env.cursor >= self.env.limit {
                    return false;
                }
                self.env.cursor += 1;
            }
            'golab2: loop {
                'lab3: {
                    if !(self.env.out_grouping(G_V, 97, 248)) {
                        break 'lab3;
                    }
                    break 'golab2;
                }
                if self.env.cursor >= self.env.limit {
                    return false;
                }
                self.env.cursor += 1;
            }
            self.i_p1 = self.env.cursor;
            'lab4: {
                if !(self.i_p1 < self.i_x) {
                    break 'lab4;
                }
                self.i_p1 = self.i_x;
            }
            return true;
        }
        fn r_main_suffix(&mut self) -> bool {
            let mut among_var;
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_0);
            if among_var == 0 {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_2;
            match among_var {
                1 => {
                    self.env.slice_del();
                }
                2 => {
                    if !(self.env.in_grouping_b(G_S_ENDING, 97, 229)) {
                        return false;
                    }
                    self.env.slice_del();
                }
                _ => {}
            }
            return true;
        }
        fn r_consonant_pair(&mut self) -> bool {
            let mut v_1 = self.env.limit - self.env.cursor;
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_3 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_1) == 0 {
                self.env.limit_backward = v_3;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_3;
            self.env.cursor = self.env.limit - v_1;
            if self.env.cursor <= self.env.limit_backward {
                return false;
            }
            self.env.cursor -= 1;
            self.env.bra = self.env.cursor;
            self.env.slice_del();
            return true;
        }
        fn r_other_suffix(&mut self) -> bool {
            let mut among_var;
            let mut v_1 = self.env.limit - self.env.cursor;
            'lab0: {
                self.env.ket = self.env.cursor;
                if !(self.env.eq_s_b("st")) {
                    break 'lab0;
                }
                self.env.bra = self.env.cursor;
                if !(self.env.eq_s_b("ig")) {
                    break 'lab0;
                }
                self.env.slice_del();
            }
            self.env.cursor = self.env.limit - v_1;
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_3 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_2);
            if among_var == 0 {
                self.env.limit_backward = v_3;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_3;
            match among_var {
                1 => {
                    self.env.slice_del();
                    let mut v_4 = self.env.limit - self.env.cursor;
                    self.r_consonant_pair();
                    self.env.cursor = self.env.limit - v_4;
                }
                2 => {
                    self.env.slice_from("l\u{00F8}s");
                }
                _ => {}
            }
            return true;
        }
        fn r_undouble(&mut self) -> bool {
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            if !(self.env.in_grouping_b(G_C, 98, 122)) {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.s_ch = self.env.slice_to();
            self.env.limit_backward = v_2;
            if !(self.env.eq_s_b_slice(&self.s_ch)) {
                return false;
            }
            self.env.slice_del();
            return true;
        }
        fn stem(&mut self) -> bool {
            let mut v_1 = self.env.cursor;
            self.r_mark_regions();
            self.env.cursor = v_1;
            self.env.limit_backward = self.env.cursor;
            self.env.cursor = self.env.limit;
            let mut v_2 = self.env.limit - self.env.cursor;
            self.r_main_suffix();
            self.env.cursor = self.env.limit - v_2;
            let mut v_3 = self.env.limit - self.env.cursor;
            self.r_consonant_pair();
            self.env.cursor = self.env.limit - v_3;
            let mut v_4 = self.env.limit - self.env.cursor;
            self.r_other_suffix();
            self.env.cursor = self.env.limit - v_4;
            let mut v_5 = self.env.limit - self.env.cursor;
            self.r_undouble();
            self.env.cursor = self.env.limit - v_5;
            self.env.cursor = self.env.limit_backward;
            return true;
        }
    }
    pub(super) fn stem(word: &str) -> String {
        let mut st = State {
            env: Env::new(word),
            i_x: 0,
            i_p1: 0,
            s_ch: Vec::new(),
        };
        st.stem();
        st.env.into_string()
    }
}

mod finnish {
    use super::{AmongCb, Env};
    const A_0: &[AmongCb] = &[
        AmongCb {
            s: &[0x0070, 0x0061],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0073, 0x0074, 0x0069],
            substring_i: -1,
            result: 2,
            method: 0,
        },
        AmongCb {
            s: &[0x006B, 0x0061, 0x0061, 0x006E],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0068, 0x0061, 0x006E],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x006B, 0x0069, 0x006E],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0068, 0x00E4, 0x006E],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x006B, 0x00E4, 0x00E4, 0x006E],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x006B, 0x006F],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0070, 0x00E4],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x006B, 0x00F6],
            substring_i: -1,
            result: 1,
            method: 0,
        },
    ];
    const A_1: &[AmongCb] = &[
        AmongCb {
            s: &[0x006C, 0x006C, 0x0061],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006E, 0x0061],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0073, 0x0073, 0x0061],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0074, 0x0061],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006C, 0x0074, 0x0061],
            substring_i: 3,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0073, 0x0074, 0x0061],
            substring_i: 3,
            result: -1,
            method: 0,
        },
    ];
    const A_2: &[AmongCb] = &[
        AmongCb {
            s: &[0x006C, 0x006C, 0x00E4],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006E, 0x00E4],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0073, 0x0073, 0x00E4],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0074, 0x00E4],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006C, 0x0074, 0x00E4],
            substring_i: 3,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0073, 0x0074, 0x00E4],
            substring_i: 3,
            result: -1,
            method: 0,
        },
    ];
    const A_3: &[AmongCb] = &[
        AmongCb {
            s: &[0x006C, 0x006C, 0x0065],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0069, 0x006E, 0x0065],
            substring_i: -1,
            result: -1,
            method: 0,
        },
    ];
    const A_4: &[AmongCb] = &[
        AmongCb {
            s: &[0x006E, 0x0073, 0x0061],
            substring_i: -1,
            result: 3,
            method: 0,
        },
        AmongCb {
            s: &[0x006D, 0x006D, 0x0065],
            substring_i: -1,
            result: 3,
            method: 0,
        },
        AmongCb {
            s: &[0x006E, 0x006E, 0x0065],
            substring_i: -1,
            result: 3,
            method: 0,
        },
        AmongCb {
            s: &[0x006E, 0x0069],
            substring_i: -1,
            result: 2,
            method: 0,
        },
        AmongCb {
            s: &[0x0073, 0x0069],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0061, 0x006E],
            substring_i: -1,
            result: 4,
            method: 0,
        },
        AmongCb {
            s: &[0x0065, 0x006E],
            substring_i: -1,
            result: 6,
            method: 0,
        },
        AmongCb {
            s: &[0x00E4, 0x006E],
            substring_i: -1,
            result: 5,
            method: 0,
        },
        AmongCb {
            s: &[0x006E, 0x0073, 0x00E4],
            substring_i: -1,
            result: 3,
            method: 0,
        },
    ];
    const A_5: &[AmongCb] = &[
        AmongCb {
            s: &[0x0061, 0x0061],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0065, 0x0065],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0069, 0x0069],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006F, 0x006F],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0075, 0x0075],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x00E4, 0x00E4],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x00F6, 0x00F6],
            substring_i: -1,
            result: -1,
            method: 0,
        },
    ];
    const A_6: &[AmongCb] = &[
        AmongCb {
            s: &[0x0061],
            substring_i: -1,
            result: 8,
            method: 0,
        },
        AmongCb {
            s: &[0x006C, 0x006C, 0x0061],
            substring_i: 0,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006E, 0x0061],
            substring_i: 0,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0073, 0x0073, 0x0061],
            substring_i: 0,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0074, 0x0061],
            substring_i: 0,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006C, 0x0074, 0x0061],
            substring_i: 4,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0073, 0x0074, 0x0061],
            substring_i: 4,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0074, 0x0074, 0x0061],
            substring_i: 4,
            result: 2,
            method: 0,
        },
        AmongCb {
            s: &[0x006C, 0x006C, 0x0065],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0069, 0x006E, 0x0065],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006B, 0x0073, 0x0069],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006E],
            substring_i: -1,
            result: 7,
            method: 0,
        },
        AmongCb {
            s: &[0x0068, 0x0061, 0x006E],
            substring_i: 11,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0064, 0x0065, 0x006E],
            substring_i: 11,
            result: -1,
            method: 1,
        },
        AmongCb {
            s: &[0x0073, 0x0065, 0x0065, 0x006E],
            substring_i: 11,
            result: -1,
            method: 2,
        },
        AmongCb {
            s: &[0x0068, 0x0065, 0x006E],
            substring_i: 11,
            result: 2,
            method: 0,
        },
        AmongCb {
            s: &[0x0074, 0x0074, 0x0065, 0x006E],
            substring_i: 11,
            result: -1,
            method: 1,
        },
        AmongCb {
            s: &[0x0068, 0x0069, 0x006E],
            substring_i: 11,
            result: 3,
            method: 0,
        },
        AmongCb {
            s: &[0x0073, 0x0069, 0x0069, 0x006E],
            substring_i: 11,
            result: -1,
            method: 1,
        },
        AmongCb {
            s: &[0x0068, 0x006F, 0x006E],
            substring_i: 11,
            result: 4,
            method: 0,
        },
        AmongCb {
            s: &[0x0068, 0x00E4, 0x006E],
            substring_i: 11,
            result: 5,
            method: 0,
        },
        AmongCb {
            s: &[0x0068, 0x00F6, 0x006E],
            substring_i: 11,
            result: 6,
            method: 0,
        },
        AmongCb {
            s: &[0x00E4],
            substring_i: -1,
            result: 8,
            method: 0,
        },
        AmongCb {
            s: &[0x006C, 0x006C, 0x00E4],
            substring_i: 22,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006E, 0x00E4],
            substring_i: 22,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0073, 0x0073, 0x00E4],
            substring_i: 22,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0074, 0x00E4],
            substring_i: 22,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006C, 0x0074, 0x00E4],
            substring_i: 26,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0073, 0x0074, 0x00E4],
            substring_i: 26,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0074, 0x0074, 0x00E4],
            substring_i: 26,
            result: 2,
            method: 0,
        },
    ];
    const A_7: &[AmongCb] = &[
        AmongCb {
            s: &[0x0065, 0x006A, 0x0061],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006D, 0x006D, 0x0061],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0069, 0x006D, 0x006D, 0x0061],
            substring_i: 1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006D, 0x0070, 0x0061],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0069, 0x006D, 0x0070, 0x0061],
            substring_i: 3,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006D, 0x006D, 0x0069],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0069, 0x006D, 0x006D, 0x0069],
            substring_i: 5,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006D, 0x0070, 0x0069],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0069, 0x006D, 0x0070, 0x0069],
            substring_i: 7,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x0065, 0x006A, 0x00E4],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006D, 0x006D, 0x00E4],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0069, 0x006D, 0x006D, 0x00E4],
            substring_i: 10,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006D, 0x0070, 0x00E4],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0069, 0x006D, 0x0070, 0x00E4],
            substring_i: 12,
            result: -1,
            method: 0,
        },
    ];
    const A_8: &[AmongCb] = &[
        AmongCb {
            s: &[0x0069],
            substring_i: -1,
            result: -1,
            method: 0,
        },
        AmongCb {
            s: &[0x006A],
            substring_i: -1,
            result: -1,
            method: 0,
        },
    ];
    const A_9: &[AmongCb] = &[
        AmongCb {
            s: &[0x006D, 0x006D, 0x0061],
            substring_i: -1,
            result: 1,
            method: 0,
        },
        AmongCb {
            s: &[0x0069, 0x006D, 0x006D, 0x0061],
            substring_i: 0,
            result: -1,
            method: 0,
        },
    ];
    const G_AEI: &[u16] = &[17, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8];
    const G_C: &[u16] = &[119, 223, 119, 1];
    const G_V1: &[u16] = &[17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 32];
    const G_V2: &[u16] = &[17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 32];
    const G_PARTICLE_END: &[u16] = &[17, 97, 24, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 32];
    struct State {
        env: Env,
        i_p2: usize,
        i_p1: usize,
        b_ending_removed: bool,
        s_x: Vec<u16>,
    }
    impl State {
        fn call_cb(&mut self, id: u8) -> bool {
            match id {
                1 => self.r_VI(),
                2 => self.r_LONG(),
                _ => false,
            }
        }
        fn find_among_b_cb(&mut self, v: &[AmongCb]) -> i32 {
            let mut i: usize = 0;
            let mut j: usize = v.len();
            let c = self.env.cursor;
            let lb = self.env.limit_backward;
            let mut common_i: usize = 0;
            let mut common_j: usize = 0;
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
                    diff = self.env.current[c - 1 - common] as i32 - w.s[i2 as usize] as i32;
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
            loop {
                let w = &v[i];
                if common_i >= w.s.len() {
                    self.env.cursor = c - w.s.len();
                    if w.method == 0 {
                        return w.result;
                    }
                    let res = self.call_cb(w.method);
                    self.env.cursor = c - w.s.len();
                    if res {
                        return w.result;
                    }
                }
                if w.substring_i < 0 {
                    return 0;
                }
                i = w.substring_i as usize;
            }
        }
        fn r_mark_regions(&mut self) -> bool {
            self.i_p1 = self.env.limit;
            self.i_p2 = self.env.limit;
            'golab0: loop {
                let mut v_1 = self.env.cursor;
                'lab1: {
                    if !(self.env.in_grouping(G_V1, 97, 246)) {
                        break 'lab1;
                    }
                    self.env.cursor = v_1;
                    break 'golab0;
                }
                self.env.cursor = v_1;
                if self.env.cursor >= self.env.limit {
                    return false;
                }
                self.env.cursor += 1;
            }
            'golab2: loop {
                'lab3: {
                    if !(self.env.out_grouping(G_V1, 97, 246)) {
                        break 'lab3;
                    }
                    break 'golab2;
                }
                if self.env.cursor >= self.env.limit {
                    return false;
                }
                self.env.cursor += 1;
            }
            self.i_p1 = self.env.cursor;
            'golab4: loop {
                let mut v_3 = self.env.cursor;
                'lab5: {
                    if !(self.env.in_grouping(G_V1, 97, 246)) {
                        break 'lab5;
                    }
                    self.env.cursor = v_3;
                    break 'golab4;
                }
                self.env.cursor = v_3;
                if self.env.cursor >= self.env.limit {
                    return false;
                }
                self.env.cursor += 1;
            }
            'golab6: loop {
                'lab7: {
                    if !(self.env.out_grouping(G_V1, 97, 246)) {
                        break 'lab7;
                    }
                    break 'golab6;
                }
                if self.env.cursor >= self.env.limit {
                    return false;
                }
                self.env.cursor += 1;
            }
            self.i_p2 = self.env.cursor;
            return true;
        }
        fn r_R2(&mut self) -> bool {
            if !(self.i_p2 <= self.env.cursor) {
                return false;
            }
            return true;
        }
        fn r_particle_etc(&mut self) -> bool {
            let mut among_var;
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            among_var = self.find_among_b_cb(A_0);
            if among_var == 0 {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_2;
            match among_var {
                1 => {
                    if !(self.env.in_grouping_b(G_PARTICLE_END, 97, 246)) {
                        return false;
                    }
                }
                2 => {
                    if !self.r_R2() {
                        return false;
                    }
                }
                _ => {}
            }
            self.env.slice_del();
            return true;
        }
        fn r_possessive(&mut self) -> bool {
            let mut among_var;
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            among_var = self.find_among_b_cb(A_4);
            if among_var == 0 {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_2;
            match among_var {
                1 => {
                    {
                        let mut v_3 = self.env.limit - self.env.cursor;
                        'lab0: {
                            if !(self.env.eq_s_b("k")) {
                                break 'lab0;
                            }
                            return false;
                        }
                        self.env.cursor = self.env.limit - v_3;
                    }
                    self.env.slice_del();
                }
                2 => {
                    self.env.slice_del();
                    self.env.ket = self.env.cursor;
                    if !(self.env.eq_s_b("kse")) {
                        return false;
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_from("ksi");
                }
                3 => {
                    self.env.slice_del();
                }
                4 => {
                    if self.find_among_b_cb(A_1) == 0 {
                        return false;
                    }
                    self.env.slice_del();
                }
                5 => {
                    if self.find_among_b_cb(A_2) == 0 {
                        return false;
                    }
                    self.env.slice_del();
                }
                6 => {
                    if self.find_among_b_cb(A_3) == 0 {
                        return false;
                    }
                    self.env.slice_del();
                }
                _ => {}
            }
            return true;
        }
        fn r_LONG(&mut self) -> bool {
            if self.find_among_b_cb(A_5) == 0 {
                return false;
            }
            return true;
        }
        fn r_VI(&mut self) -> bool {
            if !(self.env.eq_s_b("i")) {
                return false;
            }
            if !(self.env.in_grouping_b(G_V2, 97, 246)) {
                return false;
            }
            return true;
        }
        fn r_case_ending(&mut self) -> bool {
            let mut among_var;
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            among_var = self.find_among_b_cb(A_6);
            if among_var == 0 {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_2;
            match among_var {
                1 => {
                    if !(self.env.eq_s_b("a")) {
                        return false;
                    }
                }
                2 => {
                    if !(self.env.eq_s_b("e")) {
                        return false;
                    }
                }
                3 => {
                    if !(self.env.eq_s_b("i")) {
                        return false;
                    }
                }
                4 => {
                    if !(self.env.eq_s_b("o")) {
                        return false;
                    }
                }
                5 => {
                    if !(self.env.eq_s_b("\u{00E4}")) {
                        return false;
                    }
                }
                6 => {
                    if !(self.env.eq_s_b("\u{00F6}")) {
                        return false;
                    }
                }
                7 => {
                    let mut v_3 = self.env.limit - self.env.cursor;
                    'lab0: {
                        let mut v_4 = self.env.limit - self.env.cursor;
                        'lab1: {
                            let mut v_5 = self.env.limit - self.env.cursor;
                            'lab2: {
                                if !self.r_LONG() {
                                    break 'lab2;
                                }
                                break 'lab1;
                            }
                            self.env.cursor = self.env.limit - v_5;
                            if !(self.env.eq_s_b("ie")) {
                                self.env.cursor = self.env.limit - v_3;
                                break 'lab0;
                            }
                        }
                        self.env.cursor = self.env.limit - v_4;
                        if self.env.cursor <= self.env.limit_backward {
                            self.env.cursor = self.env.limit - v_3;
                            break 'lab0;
                        }
                        self.env.cursor -= 1;
                        self.env.bra = self.env.cursor;
                    }
                }
                8 => {
                    if !(self.env.in_grouping_b(G_V1, 97, 246)) {
                        return false;
                    }
                    if !(self.env.in_grouping_b(G_C, 98, 122)) {
                        return false;
                    }
                }
                _ => {}
            }
            self.env.slice_del();
            self.b_ending_removed = true;
            return true;
        }
        fn r_other_endings(&mut self) -> bool {
            let mut among_var;
            if self.env.cursor < self.i_p2 {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_p2;
            self.env.ket = self.env.cursor;
            among_var = self.find_among_b_cb(A_7);
            if among_var == 0 {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_2;
            match among_var {
                1 => {
                    let mut v_3 = self.env.limit - self.env.cursor;
                    'lab0: {
                        if !(self.env.eq_s_b("po")) {
                            break 'lab0;
                        }
                        return false;
                    }
                    self.env.cursor = self.env.limit - v_3;
                }
                _ => {}
            }
            self.env.slice_del();
            return true;
        }
        fn r_i_plural(&mut self) -> bool {
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            if self.find_among_b_cb(A_8) == 0 {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_2;
            self.env.slice_del();
            return true;
        }
        fn r_t_plural(&mut self) -> bool {
            let mut among_var;
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            if !(self.env.eq_s_b("t")) {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.bra = self.env.cursor;
            let mut v_3 = self.env.limit - self.env.cursor;
            if !(self.env.in_grouping_b(G_V1, 97, 246)) {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.cursor = self.env.limit - v_3;
            self.env.slice_del();
            self.env.limit_backward = v_2;
            if self.env.cursor < self.i_p2 {
                return false;
            }
            let mut v_5 = self.env.limit_backward;
            self.env.limit_backward = self.i_p2;
            self.env.ket = self.env.cursor;
            among_var = self.find_among_b_cb(A_9);
            if among_var == 0 {
                self.env.limit_backward = v_5;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_5;
            match among_var {
                1 => {
                    let mut v_6 = self.env.limit - self.env.cursor;
                    'lab0: {
                        if !(self.env.eq_s_b("po")) {
                            break 'lab0;
                        }
                        return false;
                    }
                    self.env.cursor = self.env.limit - v_6;
                }
                _ => {}
            }
            self.env.slice_del();
            return true;
        }
        fn r_tidy(&mut self) -> bool {
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            let mut v_3 = self.env.limit - self.env.cursor;
            'lab0: {
                let mut v_4 = self.env.limit - self.env.cursor;
                if !self.r_LONG() {
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_4;
                self.env.ket = self.env.cursor;
                if self.env.cursor <= self.env.limit_backward {
                    break 'lab0;
                }
                self.env.cursor -= 1;
                self.env.bra = self.env.cursor;
                self.env.slice_del();
            }
            self.env.cursor = self.env.limit - v_3;
            let mut v_5 = self.env.limit - self.env.cursor;
            'lab1: {
                self.env.ket = self.env.cursor;
                if !(self.env.in_grouping_b(G_AEI, 97, 228)) {
                    break 'lab1;
                }
                self.env.bra = self.env.cursor;
                if !(self.env.in_grouping_b(G_C, 98, 122)) {
                    break 'lab1;
                }
                self.env.slice_del();
            }
            self.env.cursor = self.env.limit - v_5;
            let mut v_6 = self.env.limit - self.env.cursor;
            'lab2: {
                self.env.ket = self.env.cursor;
                if !(self.env.eq_s_b("j")) {
                    break 'lab2;
                }
                self.env.bra = self.env.cursor;
                'lab3: {
                    let mut v_7 = self.env.limit - self.env.cursor;
                    'lab4: {
                        if !(self.env.eq_s_b("o")) {
                            break 'lab4;
                        }
                        break 'lab3;
                    }
                    self.env.cursor = self.env.limit - v_7;
                    if !(self.env.eq_s_b("u")) {
                        break 'lab2;
                    }
                }
                self.env.slice_del();
            }
            self.env.cursor = self.env.limit - v_6;
            let mut v_8 = self.env.limit - self.env.cursor;
            'lab5: {
                self.env.ket = self.env.cursor;
                if !(self.env.eq_s_b("o")) {
                    break 'lab5;
                }
                self.env.bra = self.env.cursor;
                if !(self.env.eq_s_b("j")) {
                    break 'lab5;
                }
                self.env.slice_del();
            }
            self.env.cursor = self.env.limit - v_8;
            self.env.limit_backward = v_2;
            'golab6: loop {
                let mut v_9 = self.env.limit - self.env.cursor;
                'lab7: {
                    if !(self.env.out_grouping_b(G_V1, 97, 246)) {
                        break 'lab7;
                    }
                    self.env.cursor = self.env.limit - v_9;
                    break 'golab6;
                }
                self.env.cursor = self.env.limit - v_9;
                if self.env.cursor <= self.env.limit_backward {
                    return false;
                }
                self.env.cursor -= 1;
            }
            self.env.ket = self.env.cursor;
            if !(self.env.in_grouping_b(G_C, 98, 122)) {
                return false;
            }
            self.env.bra = self.env.cursor;
            self.s_x = self.env.slice_to();
            if !(self.env.eq_s_b_slice(&self.s_x)) {
                return false;
            }
            self.env.slice_del();
            return true;
        }
        fn stem(&mut self) -> bool {
            let mut v_1 = self.env.cursor;
            self.r_mark_regions();
            self.env.cursor = v_1;
            self.b_ending_removed = false;
            self.env.limit_backward = self.env.cursor;
            self.env.cursor = self.env.limit;
            let mut v_2 = self.env.limit - self.env.cursor;
            self.r_particle_etc();
            self.env.cursor = self.env.limit - v_2;
            let mut v_3 = self.env.limit - self.env.cursor;
            self.r_possessive();
            self.env.cursor = self.env.limit - v_3;
            let mut v_4 = self.env.limit - self.env.cursor;
            self.r_case_ending();
            self.env.cursor = self.env.limit - v_4;
            let mut v_5 = self.env.limit - self.env.cursor;
            self.r_other_endings();
            self.env.cursor = self.env.limit - v_5;
            'lab0: {
                'lab1: {
                    if !(self.b_ending_removed) {
                        break 'lab1;
                    }
                    let mut v_7 = self.env.limit - self.env.cursor;
                    self.r_i_plural();
                    self.env.cursor = self.env.limit - v_7;
                    break 'lab0;
                }
                let mut v_8 = self.env.limit - self.env.cursor;
                self.r_t_plural();
                self.env.cursor = self.env.limit - v_8;
            }
            let mut v_9 = self.env.limit - self.env.cursor;
            self.r_tidy();
            self.env.cursor = self.env.limit - v_9;
            self.env.cursor = self.env.limit_backward;
            return true;
        }
    }
    pub(super) fn stem(word: &str) -> String {
        let mut st = State {
            env: Env::new(word),
            i_p2: 0,
            i_p1: 0,
            b_ending_removed: false,
            s_x: Vec::new(),
        };
        st.stem();
        st.env.into_string()
    }
}

mod hungarian {
    use super::{Among, Env};
    const A_0: &[Among] = &[
        Among {
            s: &[0x0063, 0x0073],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x007A, 0x0073],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0067, 0x0079],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006C, 0x0079],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0079],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0079],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x007A, 0x0073],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_1: &[Among] = &[
        Among {
            s: &[0x00E1],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E9],
            substring_i: -1,
            result: 2,
        },
    ];
    const A_2: &[Among] = &[
        Among {
            s: &[0x0062, 0x0062],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0063, 0x0063],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0064],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0066, 0x0066],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0067, 0x0067],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006A, 0x006A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006B, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006C, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006D, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0070, 0x0070],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0072, 0x0072],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0063, 0x0063, 0x0073],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0073],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x007A, 0x007A, 0x0073],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0074],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0076, 0x0076],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0067, 0x0067, 0x0079],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006C, 0x006C, 0x0079],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x006E, 0x0079],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0074, 0x0079],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0073, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x007A, 0x007A],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_3: &[Among] = &[
        Among {
            s: &[0x0061, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006C],
            substring_i: -1,
            result: 1,
        },
    ];
    const A_4: &[Among] = &[
        Among {
            s: &[0x0062, 0x0061],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0072, 0x0061],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0062, 0x0065],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0072, 0x0065],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0069, 0x0067],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0061, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0065, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0076, 0x0061, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0076, 0x0065, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0075, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x00E1, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x00E9, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0062, 0x00F3, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0072, 0x00F3, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x00F3, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x00FC, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0062, 0x0151, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0072, 0x0151, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0151, 0x006C],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0061, 0x006E],
            substring_i: 19,
            result: -1,
        },
        Among {
            s: &[0x0062, 0x0061, 0x006E],
            substring_i: 20,
            result: -1,
        },
        Among {
            s: &[0x0065, 0x006E],
            substring_i: 19,
            result: -1,
        },
        Among {
            s: &[0x0062, 0x0065, 0x006E],
            substring_i: 22,
            result: -1,
        },
        Among {
            s: &[0x006B, 0x00E9, 0x0070, 0x0070, 0x0065, 0x006E],
            substring_i: 22,
            result: -1,
        },
        Among {
            s: &[0x006F, 0x006E],
            substring_i: 19,
            result: -1,
        },
        Among {
            s: &[0x00F6, 0x006E],
            substring_i: 19,
            result: -1,
        },
        Among {
            s: &[0x006B, 0x00E9, 0x0070, 0x0070],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006B, 0x006F, 0x0072],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0061, 0x0074],
            substring_i: 29,
            result: -1,
        },
        Among {
            s: &[0x0065, 0x0074],
            substring_i: 29,
            result: -1,
        },
        Among {
            s: &[0x006B, 0x00E9, 0x006E, 0x0074],
            substring_i: 29,
            result: -1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x006B, 0x00E9, 0x006E, 0x0074],
            substring_i: 32,
            result: -1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x006B, 0x00E9, 0x006E, 0x0074],
            substring_i: 32,
            result: -1,
        },
        Among {
            s: &[0x006F, 0x006E, 0x006B, 0x00E9, 0x006E, 0x0074],
            substring_i: 32,
            result: -1,
        },
        Among {
            s: &[0x006F, 0x0074],
            substring_i: 29,
            result: -1,
        },
        Among {
            s: &[0x00E9, 0x0072, 0x0074],
            substring_i: 29,
            result: -1,
        },
        Among {
            s: &[0x00F6, 0x0074],
            substring_i: 29,
            result: -1,
        },
        Among {
            s: &[0x0068, 0x0065, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0068, 0x006F, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0068, 0x00F6, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0076, 0x00E1],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0076, 0x00E9],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_5: &[Among] = &[
        Among {
            s: &[0x00E1, 0x006E],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x00E9, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x006E, 0x006B, 0x00E9, 0x006E, 0x0074],
            substring_i: -1,
            result: 2,
        },
    ];
    const A_6: &[Among] = &[
        Among {
            s: &[0x0073, 0x0074, 0x0075, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0074, 0x0075, 0x006C],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0073, 0x0074, 0x0075, 0x006C],
            substring_i: 0,
            result: 2,
        },
        Among {
            s: &[0x0073, 0x0074, 0x00FC, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0074, 0x00FC, 0x006C],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x0073, 0x0074, 0x00FC, 0x006C],
            substring_i: 3,
            result: 3,
        },
    ];
    const A_7: &[Among] = &[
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
    ];
    const A_8: &[Among] = &[
        Among {
            s: &[0x006B],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0061, 0x006B],
            substring_i: 0,
            result: 3,
        },
        Among {
            s: &[0x0065, 0x006B],
            substring_i: 0,
            result: 3,
        },
        Among {
            s: &[0x006F, 0x006B],
            substring_i: 0,
            result: 3,
        },
        Among {
            s: &[0x00E1, 0x006B],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x006B],
            substring_i: 0,
            result: 2,
        },
        Among {
            s: &[0x00F6, 0x006B],
            substring_i: 0,
            result: 3,
        },
    ];
    const A_9: &[Among] = &[
        Among {
            s: &[0x00E9, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x00E9, 0x0069],
            substring_i: 0,
            result: 3,
        },
        Among {
            s: &[0x00E9, 0x00E9, 0x0069],
            substring_i: 0,
            result: 2,
        },
        Among {
            s: &[0x00E9],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006B, 0x00E9],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006B, 0x00E9],
            substring_i: 4,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006B, 0x00E9],
            substring_i: 4,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x006B, 0x00E9],
            substring_i: 4,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x006B, 0x00E9],
            substring_i: 4,
            result: 3,
        },
        Among {
            s: &[0x00E9, 0x006B, 0x00E9],
            substring_i: 4,
            result: 2,
        },
        Among {
            s: &[0x00F6, 0x006B, 0x00E9],
            substring_i: 4,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x00E9],
            substring_i: 3,
            result: 2,
        },
    ];
    const A_10: &[Among] = &[
        Among {
            s: &[0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0061],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064],
            substring_i: 2,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0064],
            substring_i: 2,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0064],
            substring_i: 2,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0064],
            substring_i: 2,
            result: 2,
        },
        Among {
            s: &[0x00E9, 0x0064],
            substring_i: 2,
            result: 3,
        },
        Among {
            s: &[0x00F6, 0x0064],
            substring_i: 2,
            result: 1,
        },
        Among {
            s: &[0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0065],
            substring_i: 9,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x006B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x006E, 0x006B],
            substring_i: 11,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x006E, 0x006B],
            substring_i: 11,
            result: 2,
        },
        Among {
            s: &[0x00E9, 0x006E, 0x006B],
            substring_i: 11,
            result: 3,
        },
        Among {
            s: &[0x00FC, 0x006E, 0x006B],
            substring_i: 11,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x006B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0075, 0x006B],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x006A, 0x0075, 0x006B],
            substring_i: 17,
            result: 2,
        },
        Among {
            s: &[0x00FC, 0x006B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x00FC, 0x006B],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x006A, 0x00FC, 0x006B],
            substring_i: 20,
            result: 3,
        },
        Among {
            s: &[0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006D],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006D],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x006D],
            substring_i: 22,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x006D],
            substring_i: 22,
            result: 2,
        },
        Among {
            s: &[0x00E9, 0x006D],
            substring_i: 22,
            result: 3,
        },
        Among {
            s: &[0x006F],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x00E9],
            substring_i: -1,
            result: 3,
        },
    ];
    const A_11: &[Among] = &[
        Among {
            s: &[0x0069, 0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069, 0x0064],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0061, 0x0069, 0x0064],
            substring_i: 1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x0064],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0065, 0x0069, 0x0064],
            substring_i: 3,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0069, 0x0064],
            substring_i: 0,
            result: 2,
        },
        Among {
            s: &[0x00E9, 0x0069, 0x0064],
            substring_i: 0,
            result: 3,
        },
        Among {
            s: &[0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069],
            substring_i: 7,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0061, 0x0069],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069],
            substring_i: 7,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0065, 0x0069],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0069],
            substring_i: 7,
            result: 2,
        },
        Among {
            s: &[0x00E9, 0x0069],
            substring_i: 7,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0065, 0x006B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x0074, 0x0065, 0x006B],
            substring_i: 14,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0065, 0x0069, 0x0074, 0x0065, 0x006B],
            substring_i: 15,
            result: 1,
        },
        Among {
            s: &[0x00E9, 0x0069, 0x0074, 0x0065, 0x006B],
            substring_i: 14,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x006B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069, 0x006B],
            substring_i: 18,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0061, 0x0069, 0x006B],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x006B],
            substring_i: 18,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0065, 0x0069, 0x006B],
            substring_i: 21,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0069, 0x006B],
            substring_i: 18,
            result: 2,
        },
        Among {
            s: &[0x00E9, 0x0069, 0x006B],
            substring_i: 18,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x006E, 0x006B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069, 0x006E, 0x006B],
            substring_i: 25,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0061, 0x0069, 0x006E, 0x006B],
            substring_i: 26,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x006E, 0x006B],
            substring_i: 25,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0065, 0x0069, 0x006E, 0x006B],
            substring_i: 28,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0069, 0x006E, 0x006B],
            substring_i: 25,
            result: 2,
        },
        Among {
            s: &[0x00E9, 0x0069, 0x006E, 0x006B],
            substring_i: 25,
            result: 3,
        },
        Among {
            s: &[0x0061, 0x0069, 0x0074, 0x006F, 0x006B],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0061, 0x0069, 0x0074, 0x006F, 0x006B],
            substring_i: 32,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0069, 0x0074, 0x006F, 0x006B],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069, 0x006D],
            substring_i: 35,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0061, 0x0069, 0x006D],
            substring_i: 36,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x006D],
            substring_i: 35,
            result: 1,
        },
        Among {
            s: &[0x006A, 0x0065, 0x0069, 0x006D],
            substring_i: 38,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0069, 0x006D],
            substring_i: 35,
            result: 2,
        },
        Among {
            s: &[0x00E9, 0x0069, 0x006D],
            substring_i: 35,
            result: 3,
        },
    ];
    const G_V: &[u16] = &[
        17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 17, 36, 10, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 1, 0, 0, 0, 1,
    ];
    struct State {
        env: Env,
        i_p1: usize,
    }
    impl State {
        fn r_mark_regions(&mut self) -> bool {
            self.i_p1 = self.env.limit;
            'lab0: {
                let mut v_1 = self.env.cursor;
                'lab1: {
                    if !(self.env.in_grouping(G_V, 97, 369)) {
                        break 'lab1;
                    }
                    'golab2: loop {
                        let mut v_2 = self.env.cursor;
                        'lab3: {
                            if !(self.env.out_grouping(G_V, 97, 369)) {
                                break 'lab3;
                            }
                            self.env.cursor = v_2;
                            break 'golab2;
                        }
                        self.env.cursor = v_2;
                        if self.env.cursor >= self.env.limit {
                            break 'lab1;
                        }
                        self.env.cursor += 1;
                    }
                    'lab4: {
                        let mut v_3 = self.env.cursor;
                        'lab5: {
                            if self.env.find_among(A_0) == 0 {
                                break 'lab5;
                            }
                            break 'lab4;
                        }
                        self.env.cursor = v_3;
                        if self.env.cursor >= self.env.limit {
                            break 'lab1;
                        }
                        self.env.cursor += 1;
                    }
                    self.i_p1 = self.env.cursor;
                    break 'lab0;
                }
                self.env.cursor = v_1;
                if !(self.env.out_grouping(G_V, 97, 369)) {
                    return false;
                }
                'golab6: loop {
                    'lab7: {
                        if !(self.env.in_grouping(G_V, 97, 369)) {
                            break 'lab7;
                        }
                        break 'golab6;
                    }
                    if self.env.cursor >= self.env.limit {
                        return false;
                    }
                    self.env.cursor += 1;
                }
                self.i_p1 = self.env.cursor;
            }
            return true;
        }
        fn r_R1(&mut self) -> bool {
            if !(self.i_p1 <= self.env.cursor) {
                return false;
            }
            return true;
        }
        fn r_v_ending(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_1);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            match among_var {
                1 => {
                    self.env.slice_from("a");
                }
                2 => {
                    self.env.slice_from("e");
                }
                _ => {}
            }
            return true;
        }
        fn r_double(&mut self) -> bool {
            let mut v_1 = self.env.limit - self.env.cursor;
            if self.env.find_among_b(A_2) == 0 {
                return false;
            }
            self.env.cursor = self.env.limit - v_1;
            return true;
        }
        fn r_undouble(&mut self) -> bool {
            if self.env.cursor <= self.env.limit_backward {
                return false;
            }
            self.env.cursor -= 1;
            self.env.ket = self.env.cursor;
            {
                let c: isize = self.env.cursor as isize - 1;
                if (self.env.limit_backward as isize) > c || c > (self.env.limit as isize) {
                    return false;
                }
                self.env.cursor = c as usize;
            }
            self.env.bra = self.env.cursor;
            self.env.slice_del();
            return true;
        }
        fn r_instrum(&mut self) -> bool {
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_3) == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            if !self.r_double() {
                return false;
            }
            self.env.slice_del();
            if !self.r_undouble() {
                return false;
            }
            return true;
        }
        fn r_case(&mut self) -> bool {
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_4) == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            self.env.slice_del();
            if !self.r_v_ending() {
                return false;
            }
            return true;
        }
        fn r_case_special(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_5);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            match among_var {
                1 => {
                    self.env.slice_from("e");
                }
                2 => {
                    self.env.slice_from("a");
                }
                _ => {}
            }
            return true;
        }
        fn r_case_other(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_6);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            match among_var {
                1 => {
                    self.env.slice_del();
                }
                2 => {
                    self.env.slice_from("a");
                }
                3 => {
                    self.env.slice_from("e");
                }
                _ => {}
            }
            return true;
        }
        fn r_factive(&mut self) -> bool {
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_7) == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            if !self.r_double() {
                return false;
            }
            self.env.slice_del();
            if !self.r_undouble() {
                return false;
            }
            return true;
        }
        fn r_plural(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_8);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            match among_var {
                1 => {
                    self.env.slice_from("a");
                }
                2 => {
                    self.env.slice_from("e");
                }
                3 => {
                    self.env.slice_del();
                }
                _ => {}
            }
            return true;
        }
        fn r_owned(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_9);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            match among_var {
                1 => {
                    self.env.slice_del();
                }
                2 => {
                    self.env.slice_from("e");
                }
                3 => {
                    self.env.slice_from("a");
                }
                _ => {}
            }
            return true;
        }
        fn r_sing_owner(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_10);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            match among_var {
                1 => {
                    self.env.slice_del();
                }
                2 => {
                    self.env.slice_from("a");
                }
                3 => {
                    self.env.slice_from("e");
                }
                _ => {}
            }
            return true;
        }
        fn r_plur_owner(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_11);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            match among_var {
                1 => {
                    self.env.slice_del();
                }
                2 => {
                    self.env.slice_from("a");
                }
                3 => {
                    self.env.slice_from("e");
                }
                _ => {}
            }
            return true;
        }
        fn stem(&mut self) -> bool {
            let mut v_1 = self.env.cursor;
            self.r_mark_regions();
            self.env.cursor = v_1;
            self.env.limit_backward = self.env.cursor;
            self.env.cursor = self.env.limit;
            let mut v_2 = self.env.limit - self.env.cursor;
            self.r_instrum();
            self.env.cursor = self.env.limit - v_2;
            let mut v_3 = self.env.limit - self.env.cursor;
            self.r_case();
            self.env.cursor = self.env.limit - v_3;
            let mut v_4 = self.env.limit - self.env.cursor;
            self.r_case_special();
            self.env.cursor = self.env.limit - v_4;
            let mut v_5 = self.env.limit - self.env.cursor;
            self.r_case_other();
            self.env.cursor = self.env.limit - v_5;
            let mut v_6 = self.env.limit - self.env.cursor;
            self.r_factive();
            self.env.cursor = self.env.limit - v_6;
            let mut v_7 = self.env.limit - self.env.cursor;
            self.r_owned();
            self.env.cursor = self.env.limit - v_7;
            let mut v_8 = self.env.limit - self.env.cursor;
            self.r_sing_owner();
            self.env.cursor = self.env.limit - v_8;
            let mut v_9 = self.env.limit - self.env.cursor;
            self.r_plur_owner();
            self.env.cursor = self.env.limit - v_9;
            let mut v_10 = self.env.limit - self.env.cursor;
            self.r_plural();
            self.env.cursor = self.env.limit - v_10;
            self.env.cursor = self.env.limit_backward;
            return true;
        }
    }
    pub(super) fn stem(word: &str) -> String {
        let mut st = State {
            env: Env::new(word),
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
            s: &[0x0062, 0x0027],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0062, 0x0068],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0062, 0x0068, 0x0066],
            substring_i: 1,
            result: 2,
        },
        Among {
            s: &[0x0062, 0x0070],
            substring_i: -1,
            result: 8,
        },
        Among {
            s: &[0x0063, 0x0068],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0064, 0x0027],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0064, 0x0027, 0x0066, 0x0068],
            substring_i: 5,
            result: 2,
        },
        Among {
            s: &[0x0064, 0x0068],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0064, 0x0074],
            substring_i: -1,
            result: 9,
        },
        Among {
            s: &[0x0066, 0x0068],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0067, 0x0063],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0067, 0x0068],
            substring_i: -1,
            result: 7,
        },
        Among {
            s: &[0x0068, 0x002D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0027],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006D, 0x0062],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x006D, 0x0068],
            substring_i: -1,
            result: 10,
        },
        Among {
            s: &[0x006E, 0x002D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006E, 0x0064],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x006E, 0x0067],
            substring_i: -1,
            result: 7,
        },
        Among {
            s: &[0x0070, 0x0068],
            substring_i: -1,
            result: 8,
        },
        Among {
            s: &[0x0073, 0x0068],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0074, 0x002D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0074, 0x0068],
            substring_i: -1,
            result: 9,
        },
        Among {
            s: &[0x0074, 0x0073],
            substring_i: -1,
            result: 3,
        },
    ];
    const A_1: &[Among] = &[
        Among {
            s: &[0x00ED, 0x006F, 0x0063, 0x0068, 0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x00ED, 0x006F, 0x0063, 0x0068, 0x0074, 0x0061],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0065],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0069, 0x0072, 0x0065],
            substring_i: 2,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0062, 0x0068],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0061, 0x0062, 0x0068],
            substring_i: 4,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0062, 0x0068],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069, 0x0062, 0x0068],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006D, 0x0068],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0061, 0x006D, 0x0068],
            substring_i: 8,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006D, 0x0068],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069, 0x006D, 0x0068],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x006F, 0x0063, 0x0068, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x00ED, 0x006F, 0x0063, 0x0068, 0x0074],
            substring_i: 12,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x00ED],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0069, 0x0072, 0x00ED],
            substring_i: 14,
            result: 2,
        },
    ];
    const A_2: &[Among] = &[
        Among {
            s: &[
                0x00F3, 0x0069, 0x0064, 0x0065, 0x0061, 0x0063, 0x0068, 0x0061,
            ],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0070, 0x0061, 0x0074, 0x0061, 0x0063, 0x0068, 0x0061],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0061, 0x0063, 0x0068, 0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[
                0x0061, 0x0072, 0x0063, 0x0061, 0x0063, 0x0068, 0x0074, 0x0061,
            ],
            substring_i: 2,
            result: 2,
        },
        Among {
            s: &[0x0065, 0x0061, 0x0063, 0x0068, 0x0074, 0x0061],
            substring_i: 2,
            result: 1,
        },
        Among {
            s: &[
                0x0067, 0x0072, 0x0061, 0x0066, 0x0061, 0x00ED, 0x006F, 0x0063, 0x0068, 0x0074,
                0x0061,
            ],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0070, 0x0061, 0x0069, 0x0074, 0x0065],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0061, 0x0063, 0x0068],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0061, 0x0063, 0x0068],
            substring_i: 7,
            result: 1,
        },
        Among {
            s: &[0x00F3, 0x0069, 0x0064, 0x0065, 0x0061, 0x0063, 0x0068],
            substring_i: 8,
            result: 6,
        },
        Among {
            s: &[0x0067, 0x0069, 0x006E, 0x0065, 0x0061, 0x0063, 0x0068],
            substring_i: 8,
            result: 3,
        },
        Among {
            s: &[0x0070, 0x0061, 0x0074, 0x0061, 0x0063, 0x0068],
            substring_i: 7,
            result: 5,
        },
        Among {
            s: &[
                0x0067, 0x0072, 0x0061, 0x0066, 0x0061, 0x00ED, 0x006F, 0x0063, 0x0068,
            ],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0070, 0x0061, 0x0074, 0x0061, 0x0069, 0x0067, 0x0068],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x00F3, 0x0069, 0x0064, 0x0069, 0x0067, 0x0068],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0061, 0x0063, 0x0068, 0x0074, 0x00FA, 0x0069, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[
                0x0065, 0x0061, 0x0063, 0x0068, 0x0074, 0x00FA, 0x0069, 0x006C,
            ],
            substring_i: 15,
            result: 1,
        },
        Among {
            s: &[0x0067, 0x0069, 0x006E, 0x0065, 0x0061, 0x0073],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0067, 0x0069, 0x006E, 0x0069, 0x0073],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0061, 0x0063, 0x0068, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0063, 0x0061, 0x0063, 0x0068, 0x0074],
            substring_i: 19,
            result: 2,
        },
        Among {
            s: &[0x0065, 0x0061, 0x0063, 0x0068, 0x0074],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[
                0x0067, 0x0072, 0x0061, 0x0066, 0x0061, 0x00ED, 0x006F, 0x0063, 0x0068, 0x0074,
            ],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[
                0x0061, 0x0072, 0x0063, 0x0061, 0x0063, 0x0068, 0x0074, 0x0061, 0x00ED,
            ],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[
                0x0067, 0x0072, 0x0061, 0x0066, 0x0061, 0x00ED, 0x006F, 0x0063, 0x0068, 0x0074,
                0x0061, 0x00ED,
            ],
            substring_i: -1,
            result: 4,
        },
    ];
    const A_3: &[Among] = &[
        Among {
            s: &[0x0069, 0x006D, 0x0069, 0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069, 0x006D, 0x0069, 0x0064],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x00ED, 0x006D, 0x0069, 0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x00ED, 0x006D, 0x0069, 0x0064],
            substring_i: 2,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0064, 0x0068],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0065, 0x0061, 0x0064, 0x0068],
            substring_i: 4,
            result: 2,
        },
        Among {
            s: &[0x0066, 0x0061, 0x0069, 0x0064, 0x0068],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0066, 0x0069, 0x0064, 0x0068],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E1, 0x0069, 0x006C],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0069, 0x006E],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0074, 0x0065, 0x0061, 0x0072],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0074, 0x0061, 0x0072],
            substring_i: -1,
            result: 2,
        },
    ];
    const G_V: &[u16] = &[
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
                    self.env.slice_from("\u{00F3}id");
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

mod norwegian {
    use super::{Among, Env};
    const A_0: &[Among] = &[
        Among {
            s: &[0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0064, 0x0065],
            substring_i: 1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0064, 0x0065],
            substring_i: 1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0064, 0x0065],
            substring_i: 1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0065],
            substring_i: 1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0065],
            substring_i: 1,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0065, 0x0074, 0x0065, 0x006E, 0x0065],
            substring_i: 6,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0074, 0x0065],
            substring_i: 1,
            result: 3,
        },
        Among {
            s: &[0x0065, 0x006E],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0065, 0x0074, 0x0065, 0x006E],
            substring_i: 9,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0065, 0x0074, 0x0065, 0x0072],
            substring_i: 12,
            result: 1,
        },
        Among {
            s: &[0x0073],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0073],
            substring_i: 14,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073],
            substring_i: 14,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0064, 0x0065, 0x0073],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0064, 0x0065, 0x0073],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0065, 0x0073],
            substring_i: 16,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0065, 0x0074, 0x0065, 0x006E, 0x0065, 0x0073],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006E, 0x0073],
            substring_i: 14,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0065, 0x0074, 0x0065, 0x006E, 0x0073],
            substring_i: 21,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0073],
            substring_i: 14,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074, 0x0073],
            substring_i: 14,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0065, 0x0074],
            substring_i: 25,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0074],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0074],
            substring_i: -1,
            result: 1,
        },
    ];
    const A_1: &[Among] = &[
        Among {
            s: &[0x0064, 0x0074],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0076, 0x0074],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_2: &[Among] = &[
        Among {
            s: &[0x006C, 0x0065, 0x0067],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006C, 0x0065, 0x0067],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0067],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0069, 0x0067],
            substring_i: 2,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x0069, 0x0067],
            substring_i: 2,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006C, 0x0069, 0x0067],
            substring_i: 4,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006C, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006C, 0x006F, 0x0076],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006C, 0x006F, 0x0076],
            substring_i: 7,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x006C, 0x006F, 0x0076],
            substring_i: 7,
            result: 1,
        },
        Among {
            s: &[0x0068, 0x0065, 0x0074, 0x0073, 0x006C, 0x006F, 0x0076],
            substring_i: 9,
            result: 1,
        },
    ];
    const G_V: &[u16] = &[
        17, 65, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 48, 0, 128,
    ];
    const G_S_ENDING: &[u16] = &[119, 125, 149, 1];
    struct State {
        env: Env,
        i_x: usize,
        i_p1: usize,
    }
    impl State {
        fn r_mark_regions(&mut self) -> bool {
            self.i_p1 = self.env.limit;
            let mut v_1 = self.env.cursor;
            {
                let mut c = self.env.cursor + 3;
                if 0 > c || c > self.env.limit {
                    return false;
                }
                self.env.cursor = c;
            }
            self.i_x = self.env.cursor;
            self.env.cursor = v_1;
            'golab0: loop {
                let mut v_2 = self.env.cursor;
                'lab1: {
                    if !(self.env.in_grouping(G_V, 97, 248)) {
                        break 'lab1;
                    }
                    self.env.cursor = v_2;
                    break 'golab0;
                }
                self.env.cursor = v_2;
                if self.env.cursor >= self.env.limit {
                    return false;
                }
                self.env.cursor += 1;
            }
            'golab2: loop {
                'lab3: {
                    if !(self.env.out_grouping(G_V, 97, 248)) {
                        break 'lab3;
                    }
                    break 'golab2;
                }
                if self.env.cursor >= self.env.limit {
                    return false;
                }
                self.env.cursor += 1;
            }
            self.i_p1 = self.env.cursor;
            'lab4: {
                if !(self.i_p1 < self.i_x) {
                    break 'lab4;
                }
                self.i_p1 = self.i_x;
            }
            return true;
        }
        fn r_main_suffix(&mut self) -> bool {
            let mut among_var;
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_0);
            if among_var == 0 {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_2;
            match among_var {
                1 => {
                    self.env.slice_del();
                }
                2 => {
                    'lab0: {
                        let mut v_3 = self.env.limit - self.env.cursor;
                        'lab1: {
                            if !(self.env.in_grouping_b(G_S_ENDING, 98, 122)) {
                                break 'lab1;
                            }
                            break 'lab0;
                        }
                        self.env.cursor = self.env.limit - v_3;
                        if !(self.env.eq_s_b("k")) {
                            return false;
                        }
                        if !(self.env.out_grouping_b(G_V, 97, 248)) {
                            return false;
                        }
                    }
                    self.env.slice_del();
                }
                3 => {
                    self.env.slice_from("er");
                }
                _ => {}
            }
            return true;
        }
        fn r_consonant_pair(&mut self) -> bool {
            let mut v_1 = self.env.limit - self.env.cursor;
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_3 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_1) == 0 {
                self.env.limit_backward = v_3;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_3;
            self.env.cursor = self.env.limit - v_1;
            if self.env.cursor <= self.env.limit_backward {
                return false;
            }
            self.env.cursor -= 1;
            self.env.bra = self.env.cursor;
            self.env.slice_del();
            return true;
        }
        fn r_other_suffix(&mut self) -> bool {
            if self.env.cursor < self.i_p1 {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_p1;
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_2) == 0 {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.bra = self.env.cursor;
            self.env.limit_backward = v_2;
            self.env.slice_del();
            return true;
        }
        fn stem(&mut self) -> bool {
            let mut v_1 = self.env.cursor;
            self.r_mark_regions();
            self.env.cursor = v_1;
            self.env.limit_backward = self.env.cursor;
            self.env.cursor = self.env.limit;
            let mut v_2 = self.env.limit - self.env.cursor;
            self.r_main_suffix();
            self.env.cursor = self.env.limit - v_2;
            let mut v_3 = self.env.limit - self.env.cursor;
            self.r_consonant_pair();
            self.env.cursor = self.env.limit - v_3;
            let mut v_4 = self.env.limit - self.env.cursor;
            self.r_other_suffix();
            self.env.cursor = self.env.limit - v_4;
            self.env.cursor = self.env.limit_backward;
            return true;
        }
    }
    pub(super) fn stem(word: &str) -> String {
        let mut st = State {
            env: Env::new(word),
            i_x: 0,
            i_p1: 0,
        };
        st.stem();
        st.env.into_string()
    }
}

mod romanian {
    use super::{Among, Env};
    const A_0: &[Among] = &[
        Among {
            s: &[],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0049],
            substring_i: 0,
            result: 1,
        },
        Among {
            s: &[0x0055],
            substring_i: 0,
            result: 2,
        },
    ];
    const A_1: &[Among] = &[
        Among {
            s: &[0x0065, 0x0061],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0061, 0x0163, 0x0069, 0x0061],
            substring_i: -1,
            result: 7,
        },
        Among {
            s: &[0x0061, 0x0075, 0x0061],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x0075, 0x0061],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0061, 0x0163, 0x0069, 0x0065],
            substring_i: -1,
            result: 7,
        },
        Among {
            s: &[0x0065, 0x006C, 0x0065],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x006C, 0x0065],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0069, 0x006C, 0x0065],
            substring_i: 6,
            result: 4,
        },
        Among {
            s: &[0x0069, 0x0065, 0x0069],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0065, 0x0069],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0069, 0x0069],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0075, 0x006C, 0x0075, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006C, 0x006F, 0x0072],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x006C, 0x006F, 0x0072],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0069, 0x0069, 0x006C, 0x006F, 0x0072],
            substring_i: 14,
            result: 4,
        },
    ];
    const A_2: &[Among] = &[
        Among {
            s: &[0x0069, 0x0063, 0x0061, 0x006C, 0x0061],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069, 0x0076, 0x0061],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0069, 0x0076, 0x0061],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0069, 0x0076, 0x0061],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0061, 0x006C, 0x0065],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0061, 0x0163, 0x0069, 0x0075, 0x006E, 0x0065],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0163, 0x0069, 0x0075, 0x006E, 0x0065],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0061, 0x0074, 0x006F, 0x0061, 0x0072, 0x0065],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0074, 0x006F, 0x0061, 0x0072, 0x0065],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0103, 0x0074, 0x006F, 0x0061, 0x0072, 0x0065],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069, 0x0074, 0x0061, 0x0074, 0x0065],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[
                0x0061, 0x0062, 0x0069, 0x006C, 0x0069, 0x0074, 0x0061, 0x0074, 0x0065,
            ],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[
                0x0069, 0x0062, 0x0069, 0x006C, 0x0069, 0x0074, 0x0061, 0x0074, 0x0065,
            ],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0069, 0x0074, 0x0061, 0x0074, 0x0065],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069, 0x0076, 0x0065],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0069, 0x0076, 0x0065],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0069, 0x0076, 0x0065],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0061, 0x006C, 0x0069],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0061, 0x0074, 0x006F, 0x0072, 0x0069],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0061, 0x0074, 0x006F, 0x0072, 0x0069],
            substring_i: 18,
            result: 4,
        },
        Among {
            s: &[0x0069, 0x0074, 0x006F, 0x0072, 0x0069],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0103, 0x0074, 0x006F, 0x0072, 0x0069],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069, 0x0074, 0x0061, 0x0074, 0x0069],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[
                0x0061, 0x0062, 0x0069, 0x006C, 0x0069, 0x0074, 0x0061, 0x0074, 0x0069,
            ],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0069, 0x0074, 0x0061, 0x0074, 0x0069],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069, 0x0076, 0x0069],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0069, 0x0076, 0x0069],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0069, 0x0076, 0x0069],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069, 0x0074, 0x0103, 0x0069],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[
                0x0061, 0x0062, 0x0069, 0x006C, 0x0069, 0x0074, 0x0103, 0x0069,
            ],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0069, 0x0074, 0x0103, 0x0069],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069, 0x0074, 0x0103, 0x0163, 0x0069],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[
                0x0061, 0x0062, 0x0069, 0x006C, 0x0069, 0x0074, 0x0103, 0x0163, 0x0069,
            ],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0069, 0x0074, 0x0103, 0x0163, 0x0069],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0061, 0x006C],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0061, 0x0074, 0x006F, 0x0072],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0061, 0x0074, 0x006F, 0x0072],
            substring_i: 35,
            result: 4,
        },
        Among {
            s: &[0x0069, 0x0074, 0x006F, 0x0072],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0103, 0x0074, 0x006F, 0x0072],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069, 0x0076],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0069, 0x0076],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0069, 0x0076],
            substring_i: -1,
            result: 6,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0061, 0x006C, 0x0103],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069, 0x0076, 0x0103],
            substring_i: -1,
            result: 4,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0069, 0x0076, 0x0103],
            substring_i: -1,
            result: 5,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0069, 0x0076, 0x0103],
            substring_i: -1,
            result: 6,
        },
    ];
    const A_3: &[Among] = &[
        Among {
            s: &[0x0069, 0x0063, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0062, 0x0069, 0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0062, 0x0069, 0x006C, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0061, 0x0073, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0074, 0x0061],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0075, 0x0074, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0063],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0062, 0x0069, 0x006C, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0062, 0x0069, 0x006C, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x006D, 0x0065],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x0075, 0x006E, 0x0065],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x006F, 0x0061, 0x0073, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0061, 0x0074, 0x0065],
            substring_i: 17,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0074, 0x0065],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0075, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0062, 0x0069, 0x006C, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0062, 0x0069, 0x006C, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0075, 0x006E, 0x0069],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0074, 0x006F, 0x0072, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0061, 0x0074, 0x0069],
            substring_i: 30,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0074, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0074, 0x0069],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0075, 0x0074, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x015F, 0x0074, 0x0069],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0103, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x015F, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0103, 0x0163, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0062, 0x0069, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0062, 0x0069, 0x006C],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x006D],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0061, 0x0074, 0x006F, 0x0072],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0073],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0074],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0075, 0x0074],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0076],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0063, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0062, 0x0069, 0x006C, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0062, 0x0069, 0x006C, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x006F, 0x0061, 0x0073, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0074, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0074, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006E, 0x0074, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0074, 0x0103],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x0075, 0x0074, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0076, 0x0103],
            substring_i: -1,
            result: 1,
        },
    ];
    const A_4: &[Among] = &[
        Among {
            s: &[0x0065, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0073, 0x0063],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0103, 0x0073, 0x0063],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006E, 0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x006E, 0x0064],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0072, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x0072, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0065],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x0073, 0x0065],
            substring_i: 10,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0065],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0073, 0x0065],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x0073, 0x0065],
            substring_i: 10,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x015F, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0103, 0x015F, 0x0074, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x007A, 0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0061, 0x0069],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0061, 0x0069],
            substring_i: 19,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x0069],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0065, 0x015F, 0x0074, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0103, 0x015F, 0x0074, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x007A, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x015F, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x015F, 0x0069],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0065, 0x015F, 0x0069],
            substring_i: 29,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x0073, 0x0065, 0x015F, 0x0069],
            substring_i: 29,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0065, 0x015F, 0x0069],
            substring_i: 29,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0073, 0x0065, 0x015F, 0x0069],
            substring_i: 29,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x0073, 0x0065, 0x015F, 0x0069],
            substring_i: 29,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x015F, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x015F, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x015F, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0163, 0x0069],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0065, 0x0061, 0x0163, 0x0069],
            substring_i: 38,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0061, 0x0163, 0x0069],
            substring_i: 38,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0163, 0x0069],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x0163, 0x0069],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x00E2, 0x0163, 0x0069],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0103, 0x0163, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x0072, 0x0103, 0x0163, 0x0069],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0065, 0x0072, 0x0103, 0x0163, 0x0069],
            substring_i: 45,
            result: 1,
        },
        Among {
            s: &[
                0x0073, 0x0065, 0x0073, 0x0065, 0x0072, 0x0103, 0x0163, 0x0069,
            ],
            substring_i: 45,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0065, 0x0072, 0x0103, 0x0163, 0x0069],
            substring_i: 45,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0073, 0x0065, 0x0072, 0x0103, 0x0163, 0x0069],
            substring_i: 45,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x0073, 0x0065, 0x0072, 0x0103, 0x0163, 0x0069],
            substring_i: 45,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0103, 0x0163, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0072, 0x0103, 0x0163, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x0072, 0x0103, 0x0163, 0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x006D],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0061, 0x006D],
            substring_i: 54,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0061, 0x006D],
            substring_i: 54,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x006D],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0065, 0x006D],
            substring_i: 57,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x0073, 0x0065, 0x006D],
            substring_i: 57,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0065, 0x006D],
            substring_i: 57,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0073, 0x0065, 0x006D],
            substring_i: 57,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x0073, 0x0065, 0x006D],
            substring_i: 57,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006D],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x00E2, 0x006D],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0103, 0x006D],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0103, 0x006D],
            substring_i: 65,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x0072, 0x0103, 0x006D],
            substring_i: 65,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0065, 0x0072, 0x0103, 0x006D],
            substring_i: 67,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x0073, 0x0065, 0x0072, 0x0103, 0x006D],
            substring_i: 67,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0065, 0x0072, 0x0103, 0x006D],
            substring_i: 67,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0073, 0x0065, 0x0072, 0x0103, 0x006D],
            substring_i: 67,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x0073, 0x0065, 0x0072, 0x0103, 0x006D],
            substring_i: 67,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0103, 0x006D],
            substring_i: 65,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0072, 0x0103, 0x006D],
            substring_i: 65,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x0072, 0x0103, 0x006D],
            substring_i: 65,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0061, 0x0075],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0061, 0x0075],
            substring_i: 76,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x006E, 0x0064, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x006E, 0x0064, 0x0075],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x007A],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0061, 0x0073, 0x0063, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0061, 0x0072, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x0072, 0x0103],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0061, 0x0073, 0x0065, 0x0072, 0x0103],
            substring_i: 84,
            result: 1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x0073, 0x0065, 0x0072, 0x0103],
            substring_i: 84,
            result: 2,
        },
        Among {
            s: &[0x0069, 0x0073, 0x0065, 0x0072, 0x0103],
            substring_i: 84,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0073, 0x0065, 0x0072, 0x0103],
            substring_i: 84,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x0073, 0x0065, 0x0072, 0x0103],
            substring_i: 84,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0072, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0075, 0x0072, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x00E2, 0x0072, 0x0103],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065, 0x0061, 0x007A, 0x0103],
            substring_i: -1,
            result: 1,
        },
    ];
    const A_5: &[Among] = &[
        Among {
            s: &[0x0061],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0065],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0069, 0x0065],
            substring_i: 1,
            result: 1,
        },
        Among {
            s: &[0x0069],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0103],
            substring_i: -1,
            result: 1,
        },
    ];
    const G_V: &[u16] = &[
        17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 32, 0, 0, 4,
    ];
    struct State {
        env: Env,
        i_p2: usize,
        i_p1: usize,
        i_pv: usize,
        b_standard_suffix_removed: bool,
    }
    impl State {
        fn r_prelude(&mut self) -> bool {
            'wloop0: loop {
                let mut v_1 = self.env.cursor;
                'lab0: {
                    'golab1: loop {
                        let mut v_2 = self.env.cursor;
                        'lab2: {
                            if !(self.env.in_grouping(G_V, 97, 259)) {
                                break 'lab2;
                            }
                            self.env.bra = self.env.cursor;
                            'lab3: {
                                let mut v_3 = self.env.cursor;
                                'lab4: {
                                    if !(self.env.eq_s("u")) {
                                        break 'lab4;
                                    }
                                    self.env.ket = self.env.cursor;
                                    if !(self.env.in_grouping(G_V, 97, 259)) {
                                        break 'lab4;
                                    }
                                    self.env.slice_from("U");
                                    break 'lab3;
                                }
                                self.env.cursor = v_3;
                                if !(self.env.eq_s("i")) {
                                    break 'lab2;
                                }
                                self.env.ket = self.env.cursor;
                                if !(self.env.in_grouping(G_V, 97, 259)) {
                                    break 'lab2;
                                }
                                self.env.slice_from("I");
                            }
                            self.env.cursor = v_2;
                            break 'golab1;
                        }
                        self.env.cursor = v_2;
                        if self.env.cursor >= self.env.limit {
                            break 'lab0;
                        }
                        self.env.cursor += 1;
                    }
                    continue 'wloop0;
                }
                self.env.cursor = v_1;
                break 'wloop0;
            }
            return true;
        }
        fn r_mark_regions(&mut self) -> bool {
            self.i_pv = self.env.limit;
            self.i_p1 = self.env.limit;
            self.i_p2 = self.env.limit;
            let mut v_1 = self.env.cursor;
            'lab0: {
                'lab1: {
                    let mut v_2 = self.env.cursor;
                    'lab2: {
                        if !(self.env.in_grouping(G_V, 97, 259)) {
                            break 'lab2;
                        }
                        'lab3: {
                            let mut v_3 = self.env.cursor;
                            'lab4: {
                                if !(self.env.out_grouping(G_V, 97, 259)) {
                                    break 'lab4;
                                }
                                'golab5: loop {
                                    'lab6: {
                                        if !(self.env.in_grouping(G_V, 97, 259)) {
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
                            if !(self.env.in_grouping(G_V, 97, 259)) {
                                break 'lab2;
                            }
                            'golab7: loop {
                                'lab8: {
                                    if !(self.env.out_grouping(G_V, 97, 259)) {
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
                    if !(self.env.out_grouping(G_V, 97, 259)) {
                        break 'lab0;
                    }
                    'lab9: {
                        let mut v_6 = self.env.cursor;
                        'lab10: {
                            if !(self.env.out_grouping(G_V, 97, 259)) {
                                break 'lab10;
                            }
                            'golab11: loop {
                                'lab12: {
                                    if !(self.env.in_grouping(G_V, 97, 259)) {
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
                        if !(self.env.in_grouping(G_V, 97, 259)) {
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
                        if !(self.env.in_grouping(G_V, 97, 259)) {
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
                        if !(self.env.out_grouping(G_V, 97, 259)) {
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
                        if !(self.env.in_grouping(G_V, 97, 259)) {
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
                        if !(self.env.out_grouping(G_V, 97, 259)) {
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
        fn r_postlude(&mut self) -> bool {
            let mut among_var;
            'wloop0: loop {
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
                            self.env.slice_from("i");
                        }
                        2 => {
                            self.env.slice_from("u");
                        }
                        3 => {
                            if self.env.cursor >= self.env.limit {
                                break 'lab0;
                            }
                            self.env.cursor += 1;
                        }
                        _ => {}
                    }
                    continue 'wloop0;
                }
                self.env.cursor = v_1;
                break 'wloop0;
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
        fn r_step_0(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_1);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            match among_var {
                1 => {
                    self.env.slice_del();
                }
                2 => {
                    self.env.slice_from("a");
                }
                3 => {
                    self.env.slice_from("e");
                }
                4 => {
                    self.env.slice_from("i");
                }
                5 => {
                    {
                        let mut v_1 = self.env.limit - self.env.cursor;
                        'lab0: {
                            if !(self.env.eq_s_b("ab")) {
                                break 'lab0;
                            }
                            return false;
                        }
                        self.env.cursor = self.env.limit - v_1;
                    }
                    self.env.slice_from("i");
                }
                6 => {
                    self.env.slice_from("at");
                }
                7 => {
                    self.env.slice_from("a\u{0163}i");
                }
                _ => {}
            }
            return true;
        }
        fn r_combo_suffix(&mut self) -> bool {
            let mut among_var;
            let mut v_1 = self.env.limit - self.env.cursor;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_2);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R1() {
                return false;
            }
            match among_var {
                1 => {
                    self.env.slice_from("abil");
                }
                2 => {
                    self.env.slice_from("ibil");
                }
                3 => {
                    self.env.slice_from("iv");
                }
                4 => {
                    self.env.slice_from("ic");
                }
                5 => {
                    self.env.slice_from("at");
                }
                6 => {
                    self.env.slice_from("it");
                }
                _ => {}
            }
            self.b_standard_suffix_removed = true;
            self.env.cursor = self.env.limit - v_1;
            return true;
        }
        fn r_standard_suffix(&mut self) -> bool {
            let mut among_var;
            self.b_standard_suffix_removed = false;
            'wloop0: loop {
                let mut v_1 = self.env.limit - self.env.cursor;
                'lab0: {
                    if !self.r_combo_suffix() {
                        break 'lab0;
                    }
                    continue 'wloop0;
                }
                self.env.cursor = self.env.limit - v_1;
                break 'wloop0;
            }
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_3);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_R2() {
                return false;
            }
            match among_var {
                1 => {
                    self.env.slice_del();
                }
                2 => {
                    if !(self.env.eq_s_b("\u{0163}")) {
                        return false;
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_from("t");
                }
                3 => {
                    self.env.slice_from("ist");
                }
                _ => {}
            }
            self.b_standard_suffix_removed = true;
            return true;
        }
        fn r_verb_suffix(&mut self) -> bool {
            let mut among_var;
            if self.env.cursor < self.i_pv {
                return false;
            }
            let mut v_2 = self.env.limit_backward;
            self.env.limit_backward = self.i_pv;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_4);
            if among_var == 0 {
                self.env.limit_backward = v_2;
                return false;
            }
            self.env.bra = self.env.cursor;
            match among_var {
                1 => {
                    'lab0: {
                        let mut v_3 = self.env.limit - self.env.cursor;
                        'lab1: {
                            if !(self.env.out_grouping_b(G_V, 97, 259)) {
                                break 'lab1;
                            }
                            break 'lab0;
                        }
                        self.env.cursor = self.env.limit - v_3;
                        if !(self.env.eq_s_b("u")) {
                            self.env.limit_backward = v_2;
                            return false;
                        }
                    }
                    self.env.slice_del();
                }
                2 => {
                    self.env.slice_del();
                }
                _ => {}
            }
            self.env.limit_backward = v_2;
            return true;
        }
        fn r_vowel_suffix(&mut self) -> bool {
            self.env.ket = self.env.cursor;
            if self.env.find_among_b(A_5) == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            if !self.r_RV() {
                return false;
            }
            self.env.slice_del();
            return true;
        }
        fn stem(&mut self) -> bool {
            let mut v_1 = self.env.cursor;
            self.r_prelude();
            self.env.cursor = v_1;
            self.r_mark_regions();
            self.env.limit_backward = self.env.cursor;
            self.env.cursor = self.env.limit;
            let mut v_3 = self.env.limit - self.env.cursor;
            self.r_step_0();
            self.env.cursor = self.env.limit - v_3;
            let mut v_4 = self.env.limit - self.env.cursor;
            self.r_standard_suffix();
            self.env.cursor = self.env.limit - v_4;
            let mut v_5 = self.env.limit - self.env.cursor;
            'lab0: {
                'lab1: {
                    let mut v_6 = self.env.limit - self.env.cursor;
                    'lab2: {
                        if !(self.b_standard_suffix_removed) {
                            break 'lab2;
                        }
                        break 'lab1;
                    }
                    self.env.cursor = self.env.limit - v_6;
                    if !self.r_verb_suffix() {
                        break 'lab0;
                    }
                }
            }
            self.env.cursor = self.env.limit - v_5;
            let mut v_7 = self.env.limit - self.env.cursor;
            self.r_vowel_suffix();
            self.env.cursor = self.env.limit - v_7;
            self.env.cursor = self.env.limit_backward;
            let mut v_8 = self.env.cursor;
            self.r_postlude();
            self.env.cursor = v_8;
            return true;
        }
    }
    pub(super) fn stem(word: &str) -> String {
        let mut st = State {
            env: Env::new(word),
            i_p2: 0,
            i_p1: 0,
            i_pv: 0,
            b_standard_suffix_removed: false,
        };
        st.stem();
        st.env.into_string()
    }
}

mod turkish {
    use super::{Among, Env};
    const A_0: &[Among] = &[
        Among {
            s: &[0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006D, 0x0069, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0069, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006D, 0x0075, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0075, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006D, 0x00FC, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x00FC, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006D, 0x0131, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0131, 0x007A],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_1: &[Among] = &[
        Among {
            s: &[0x006C, 0x0065, 0x0072, 0x0069],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006C, 0x0061, 0x0072, 0x0131],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_2: &[Among] = &[
        Among {
            s: &[0x006E, 0x0069],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0075],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x00FC],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0131],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_3: &[Among] = &[
        Among {
            s: &[0x0069, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0075, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x00FC, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0131, 0x006E],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_4: &[Among] = &[
        Among {
            s: &[0x0061],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0065],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_5: &[Among] = &[
        Among {
            s: &[0x006E, 0x0061],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0065],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_6: &[Among] = &[
        Among {
            s: &[0x0064, 0x0061],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0061],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0065],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0065],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_7: &[Among] = &[
        Among {
            s: &[0x006E, 0x0064, 0x0061],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0064, 0x0065],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_8: &[Among] = &[
        Among {
            s: &[0x0064, 0x0061, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0061, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0065, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0065, 0x006E],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_9: &[Among] = &[
        Among {
            s: &[0x006E, 0x0064, 0x0061, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0064, 0x0065, 0x006E],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_10: &[Among] = &[
        Among {
            s: &[0x006C, 0x0061],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006C, 0x0065],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_11: &[Among] = &[
        Among {
            s: &[0x0063, 0x0061],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0063, 0x0065],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_12: &[Among] = &[
        Among {
            s: &[0x0069, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0075, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x00FC, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0131, 0x006D],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_13: &[Among] = &[
        Among {
            s: &[0x0073, 0x0069, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0075, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x00FC, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0131, 0x006E],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_14: &[Among] = &[
        Among {
            s: &[0x0069, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0075, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x00FC, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0131, 0x007A],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_15: &[Among] = &[
        Among {
            s: &[0x0073, 0x0069, 0x006E, 0x0069, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0075, 0x006E, 0x0075, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x00FC, 0x006E, 0x00FC, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0131, 0x006E, 0x0131, 0x007A],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_16: &[Among] = &[
        Among {
            s: &[0x006C, 0x0061, 0x0072],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006C, 0x0065, 0x0072],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_17: &[Among] = &[
        Among {
            s: &[0x006E, 0x0069, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0075, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x00FC, 0x007A],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006E, 0x0131, 0x007A],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_18: &[Among] = &[
        Among {
            s: &[0x0064, 0x0069, 0x0072],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0069, 0x0072],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x0072],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0075, 0x0072],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x00FC, 0x0072],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x00FC, 0x0072],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0131, 0x0072],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0131, 0x0072],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_19: &[Among] = &[
        Among {
            s: &[0x0063, 0x0061, 0x0073, 0x0131, 0x006E, 0x0061],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0063, 0x0065, 0x0073, 0x0069, 0x006E, 0x0065],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_20: &[Among] = &[
        Among {
            s: &[0x0064, 0x0069],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0069],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0069, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0069, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0075, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x00FC, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x00FC, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0131, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0131, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0069, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0069, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0075, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x00FC, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x00FC, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0131, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0131, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0069, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0069, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0075, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0075, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x00FC, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x00FC, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0131, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0131, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0075],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0075],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x00FC],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x00FC],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0064, 0x0131],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0074, 0x0131],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_21: &[Among] = &[
        Among {
            s: &[0x0073, 0x0061],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0065],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0061, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x006B],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0061, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x006D],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0061, 0x006E],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x0073, 0x0065, 0x006E],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_22: &[Among] = &[
        Among {
            s: &[0x006D, 0x0069, 0x015F],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006D, 0x0075, 0x015F],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006D, 0x00FC, 0x015F],
            substring_i: -1,
            result: -1,
        },
        Among {
            s: &[0x006D, 0x0131, 0x015F],
            substring_i: -1,
            result: -1,
        },
    ];
    const A_23: &[Among] = &[
        Among {
            s: &[0x0062],
            substring_i: -1,
            result: 1,
        },
        Among {
            s: &[0x0063],
            substring_i: -1,
            result: 2,
        },
        Among {
            s: &[0x0064],
            substring_i: -1,
            result: 3,
        },
        Among {
            s: &[0x011F],
            substring_i: -1,
            result: 4,
        },
    ];
    const G_VOWEL: &[u16] = &[
        17, 65, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 8, 0, 0, 0, 0, 0, 0, 1,
    ];
    const G_U: &[u16] = &[
        1, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 1,
    ];
    const G_VOWEL1: &[u16] = &[
        1, 64, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
    ];
    const G_VOWEL2: &[u16] = &[17, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 130];
    const G_VOWEL3: &[u16] = &[
        1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
    ];
    const G_VOWEL4: &[u16] = &[17];
    const G_VOWEL5: &[u16] = &[65];
    const G_VOWEL6: &[u16] = &[65];
    struct State {
        env: Env,
        b_continue_stemming_noun_suffixes: bool,
    }
    impl State {
        fn r_check_vowel_harmony(&mut self) -> bool {
            let mut v_1 = self.env.limit - self.env.cursor;
            'golab0: loop {
                let mut v_2 = self.env.limit - self.env.cursor;
                'lab1: {
                    if !(self.env.in_grouping_b(G_VOWEL, 97, 305)) {
                        break 'lab1;
                    }
                    self.env.cursor = self.env.limit - v_2;
                    break 'golab0;
                }
                self.env.cursor = self.env.limit - v_2;
                if self.env.cursor <= self.env.limit_backward {
                    return false;
                }
                self.env.cursor -= 1;
            }
            'lab2: {
                let mut v_3 = self.env.limit - self.env.cursor;
                'lab3: {
                    if !(self.env.eq_s_b("a")) {
                        break 'lab3;
                    }
                    'golab4: loop {
                        let mut v_4 = self.env.limit - self.env.cursor;
                        'lab5: {
                            if !(self.env.in_grouping_b(G_VOWEL1, 97, 305)) {
                                break 'lab5;
                            }
                            self.env.cursor = self.env.limit - v_4;
                            break 'golab4;
                        }
                        self.env.cursor = self.env.limit - v_4;
                        if self.env.cursor <= self.env.limit_backward {
                            break 'lab3;
                        }
                        self.env.cursor -= 1;
                    }
                    break 'lab2;
                }
                self.env.cursor = self.env.limit - v_3;
                'lab6: {
                    if !(self.env.eq_s_b("e")) {
                        break 'lab6;
                    }
                    'golab7: loop {
                        let mut v_5 = self.env.limit - self.env.cursor;
                        'lab8: {
                            if !(self.env.in_grouping_b(G_VOWEL2, 101, 252)) {
                                break 'lab8;
                            }
                            self.env.cursor = self.env.limit - v_5;
                            break 'golab7;
                        }
                        self.env.cursor = self.env.limit - v_5;
                        if self.env.cursor <= self.env.limit_backward {
                            break 'lab6;
                        }
                        self.env.cursor -= 1;
                    }
                    break 'lab2;
                }
                self.env.cursor = self.env.limit - v_3;
                'lab9: {
                    if !(self.env.eq_s_b("\u{0131}")) {
                        break 'lab9;
                    }
                    'golab10: loop {
                        let mut v_6 = self.env.limit - self.env.cursor;
                        'lab11: {
                            if !(self.env.in_grouping_b(G_VOWEL3, 97, 305)) {
                                break 'lab11;
                            }
                            self.env.cursor = self.env.limit - v_6;
                            break 'golab10;
                        }
                        self.env.cursor = self.env.limit - v_6;
                        if self.env.cursor <= self.env.limit_backward {
                            break 'lab9;
                        }
                        self.env.cursor -= 1;
                    }
                    break 'lab2;
                }
                self.env.cursor = self.env.limit - v_3;
                'lab12: {
                    if !(self.env.eq_s_b("i")) {
                        break 'lab12;
                    }
                    'golab13: loop {
                        let mut v_7 = self.env.limit - self.env.cursor;
                        'lab14: {
                            if !(self.env.in_grouping_b(G_VOWEL4, 101, 105)) {
                                break 'lab14;
                            }
                            self.env.cursor = self.env.limit - v_7;
                            break 'golab13;
                        }
                        self.env.cursor = self.env.limit - v_7;
                        if self.env.cursor <= self.env.limit_backward {
                            break 'lab12;
                        }
                        self.env.cursor -= 1;
                    }
                    break 'lab2;
                }
                self.env.cursor = self.env.limit - v_3;
                'lab15: {
                    if !(self.env.eq_s_b("o")) {
                        break 'lab15;
                    }
                    'golab16: loop {
                        let mut v_8 = self.env.limit - self.env.cursor;
                        'lab17: {
                            if !(self.env.in_grouping_b(G_VOWEL5, 111, 117)) {
                                break 'lab17;
                            }
                            self.env.cursor = self.env.limit - v_8;
                            break 'golab16;
                        }
                        self.env.cursor = self.env.limit - v_8;
                        if self.env.cursor <= self.env.limit_backward {
                            break 'lab15;
                        }
                        self.env.cursor -= 1;
                    }
                    break 'lab2;
                }
                self.env.cursor = self.env.limit - v_3;
                'lab18: {
                    if !(self.env.eq_s_b("\u{00F6}")) {
                        break 'lab18;
                    }
                    'golab19: loop {
                        let mut v_9 = self.env.limit - self.env.cursor;
                        'lab20: {
                            if !(self.env.in_grouping_b(G_VOWEL6, 246, 252)) {
                                break 'lab20;
                            }
                            self.env.cursor = self.env.limit - v_9;
                            break 'golab19;
                        }
                        self.env.cursor = self.env.limit - v_9;
                        if self.env.cursor <= self.env.limit_backward {
                            break 'lab18;
                        }
                        self.env.cursor -= 1;
                    }
                    break 'lab2;
                }
                self.env.cursor = self.env.limit - v_3;
                'lab21: {
                    if !(self.env.eq_s_b("u")) {
                        break 'lab21;
                    }
                    'golab22: loop {
                        let mut v_10 = self.env.limit - self.env.cursor;
                        'lab23: {
                            if !(self.env.in_grouping_b(G_VOWEL5, 111, 117)) {
                                break 'lab23;
                            }
                            self.env.cursor = self.env.limit - v_10;
                            break 'golab22;
                        }
                        self.env.cursor = self.env.limit - v_10;
                        if self.env.cursor <= self.env.limit_backward {
                            break 'lab21;
                        }
                        self.env.cursor -= 1;
                    }
                    break 'lab2;
                }
                self.env.cursor = self.env.limit - v_3;
                if !(self.env.eq_s_b("\u{00FC}")) {
                    return false;
                }
                'golab24: loop {
                    let mut v_11 = self.env.limit - self.env.cursor;
                    'lab25: {
                        if !(self.env.in_grouping_b(G_VOWEL6, 246, 252)) {
                            break 'lab25;
                        }
                        self.env.cursor = self.env.limit - v_11;
                        break 'golab24;
                    }
                    self.env.cursor = self.env.limit - v_11;
                    if self.env.cursor <= self.env.limit_backward {
                        return false;
                    }
                    self.env.cursor -= 1;
                }
            }
            self.env.cursor = self.env.limit - v_1;
            return true;
        }
        fn r_mark_suffix_with_optional_n_consonant(&mut self) -> bool {
            'lab0: {
                let mut v_1 = self.env.limit - self.env.cursor;
                'lab1: {
                    if !(self.env.eq_s_b("n")) {
                        break 'lab1;
                    }
                    let mut v_2 = self.env.limit - self.env.cursor;
                    if !(self.env.in_grouping_b(G_VOWEL, 97, 305)) {
                        break 'lab1;
                    }
                    self.env.cursor = self.env.limit - v_2;
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                {
                    let mut v_3 = self.env.limit - self.env.cursor;
                    'lab2: {
                        let mut v_4 = self.env.limit - self.env.cursor;
                        if !(self.env.eq_s_b("n")) {
                            break 'lab2;
                        }
                        self.env.cursor = self.env.limit - v_4;
                        return false;
                    }
                    self.env.cursor = self.env.limit - v_3;
                }
                let mut v_5 = self.env.limit - self.env.cursor;
                if self.env.cursor <= self.env.limit_backward {
                    return false;
                }
                self.env.cursor -= 1;
                if !(self.env.in_grouping_b(G_VOWEL, 97, 305)) {
                    return false;
                }
                self.env.cursor = self.env.limit - v_5;
            }
            return true;
        }
        fn r_mark_suffix_with_optional_s_consonant(&mut self) -> bool {
            'lab0: {
                let mut v_1 = self.env.limit - self.env.cursor;
                'lab1: {
                    if !(self.env.eq_s_b("s")) {
                        break 'lab1;
                    }
                    let mut v_2 = self.env.limit - self.env.cursor;
                    if !(self.env.in_grouping_b(G_VOWEL, 97, 305)) {
                        break 'lab1;
                    }
                    self.env.cursor = self.env.limit - v_2;
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                {
                    let mut v_3 = self.env.limit - self.env.cursor;
                    'lab2: {
                        let mut v_4 = self.env.limit - self.env.cursor;
                        if !(self.env.eq_s_b("s")) {
                            break 'lab2;
                        }
                        self.env.cursor = self.env.limit - v_4;
                        return false;
                    }
                    self.env.cursor = self.env.limit - v_3;
                }
                let mut v_5 = self.env.limit - self.env.cursor;
                if self.env.cursor <= self.env.limit_backward {
                    return false;
                }
                self.env.cursor -= 1;
                if !(self.env.in_grouping_b(G_VOWEL, 97, 305)) {
                    return false;
                }
                self.env.cursor = self.env.limit - v_5;
            }
            return true;
        }
        fn r_mark_suffix_with_optional_y_consonant(&mut self) -> bool {
            'lab0: {
                let mut v_1 = self.env.limit - self.env.cursor;
                'lab1: {
                    if !(self.env.eq_s_b("y")) {
                        break 'lab1;
                    }
                    let mut v_2 = self.env.limit - self.env.cursor;
                    if !(self.env.in_grouping_b(G_VOWEL, 97, 305)) {
                        break 'lab1;
                    }
                    self.env.cursor = self.env.limit - v_2;
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                {
                    let mut v_3 = self.env.limit - self.env.cursor;
                    'lab2: {
                        let mut v_4 = self.env.limit - self.env.cursor;
                        if !(self.env.eq_s_b("y")) {
                            break 'lab2;
                        }
                        self.env.cursor = self.env.limit - v_4;
                        return false;
                    }
                    self.env.cursor = self.env.limit - v_3;
                }
                let mut v_5 = self.env.limit - self.env.cursor;
                if self.env.cursor <= self.env.limit_backward {
                    return false;
                }
                self.env.cursor -= 1;
                if !(self.env.in_grouping_b(G_VOWEL, 97, 305)) {
                    return false;
                }
                self.env.cursor = self.env.limit - v_5;
            }
            return true;
        }
        fn r_mark_suffix_with_optional_U_vowel(&mut self) -> bool {
            'lab0: {
                let mut v_1 = self.env.limit - self.env.cursor;
                'lab1: {
                    if !(self.env.in_grouping_b(G_U, 105, 305)) {
                        break 'lab1;
                    }
                    let mut v_2 = self.env.limit - self.env.cursor;
                    if !(self.env.out_grouping_b(G_VOWEL, 97, 305)) {
                        break 'lab1;
                    }
                    self.env.cursor = self.env.limit - v_2;
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                {
                    let mut v_3 = self.env.limit - self.env.cursor;
                    'lab2: {
                        let mut v_4 = self.env.limit - self.env.cursor;
                        if !(self.env.in_grouping_b(G_U, 105, 305)) {
                            break 'lab2;
                        }
                        self.env.cursor = self.env.limit - v_4;
                        return false;
                    }
                    self.env.cursor = self.env.limit - v_3;
                }
                let mut v_5 = self.env.limit - self.env.cursor;
                if self.env.cursor <= self.env.limit_backward {
                    return false;
                }
                self.env.cursor -= 1;
                if !(self.env.out_grouping_b(G_VOWEL, 97, 305)) {
                    return false;
                }
                self.env.cursor = self.env.limit - v_5;
            }
            return true;
        }
        fn r_mark_possessives(&mut self) -> bool {
            if self.env.find_among_b(A_0) == 0 {
                return false;
            }
            if !self.r_mark_suffix_with_optional_U_vowel() {
                return false;
            }
            return true;
        }
        fn r_mark_sU(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if !(self.env.in_grouping_b(G_U, 105, 305)) {
                return false;
            }
            if !self.r_mark_suffix_with_optional_s_consonant() {
                return false;
            }
            return true;
        }
        fn r_mark_lArI(&mut self) -> bool {
            if self.env.find_among_b(A_1) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_yU(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if !(self.env.in_grouping_b(G_U, 105, 305)) {
                return false;
            }
            if !self.r_mark_suffix_with_optional_y_consonant() {
                return false;
            }
            return true;
        }
        fn r_mark_nU(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_2) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_nUn(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_3) == 0 {
                return false;
            }
            if !self.r_mark_suffix_with_optional_n_consonant() {
                return false;
            }
            return true;
        }
        fn r_mark_yA(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_4) == 0 {
                return false;
            }
            if !self.r_mark_suffix_with_optional_y_consonant() {
                return false;
            }
            return true;
        }
        fn r_mark_nA(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_5) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_DA(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_6) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_ndA(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_7) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_DAn(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_8) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_ndAn(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_9) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_ylA(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_10) == 0 {
                return false;
            }
            if !self.r_mark_suffix_with_optional_y_consonant() {
                return false;
            }
            return true;
        }
        fn r_mark_ki(&mut self) -> bool {
            if !(self.env.eq_s_b("ki")) {
                return false;
            }
            return true;
        }
        fn r_mark_ncA(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_11) == 0 {
                return false;
            }
            if !self.r_mark_suffix_with_optional_n_consonant() {
                return false;
            }
            return true;
        }
        fn r_mark_yUm(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_12) == 0 {
                return false;
            }
            if !self.r_mark_suffix_with_optional_y_consonant() {
                return false;
            }
            return true;
        }
        fn r_mark_sUn(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_13) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_yUz(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_14) == 0 {
                return false;
            }
            if !self.r_mark_suffix_with_optional_y_consonant() {
                return false;
            }
            return true;
        }
        fn r_mark_sUnUz(&mut self) -> bool {
            if self.env.find_among_b(A_15) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_lAr(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_16) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_nUz(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_17) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_DUr(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_18) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_cAsInA(&mut self) -> bool {
            if self.env.find_among_b(A_19) == 0 {
                return false;
            }
            return true;
        }
        fn r_mark_yDU(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_20) == 0 {
                return false;
            }
            if !self.r_mark_suffix_with_optional_y_consonant() {
                return false;
            }
            return true;
        }
        fn r_mark_ysA(&mut self) -> bool {
            if self.env.find_among_b(A_21) == 0 {
                return false;
            }
            if !self.r_mark_suffix_with_optional_y_consonant() {
                return false;
            }
            return true;
        }
        fn r_mark_ymUs_(&mut self) -> bool {
            if !self.r_check_vowel_harmony() {
                return false;
            }
            if self.env.find_among_b(A_22) == 0 {
                return false;
            }
            if !self.r_mark_suffix_with_optional_y_consonant() {
                return false;
            }
            return true;
        }
        fn r_mark_yken(&mut self) -> bool {
            if !(self.env.eq_s_b("ken")) {
                return false;
            }
            if !self.r_mark_suffix_with_optional_y_consonant() {
                return false;
            }
            return true;
        }
        fn r_stem_nominal_verb_suffixes(&mut self) -> bool {
            self.env.ket = self.env.cursor;
            self.b_continue_stemming_noun_suffixes = true;
            'lab0: {
                let mut v_1 = self.env.limit - self.env.cursor;
                'lab1: {
                    'lab2: {
                        let mut v_2 = self.env.limit - self.env.cursor;
                        'lab3: {
                            if !self.r_mark_ymUs_() {
                                break 'lab3;
                            }
                            break 'lab2;
                        }
                        self.env.cursor = self.env.limit - v_2;
                        'lab4: {
                            if !self.r_mark_yDU() {
                                break 'lab4;
                            }
                            break 'lab2;
                        }
                        self.env.cursor = self.env.limit - v_2;
                        'lab5: {
                            if !self.r_mark_ysA() {
                                break 'lab5;
                            }
                            break 'lab2;
                        }
                        self.env.cursor = self.env.limit - v_2;
                        if !self.r_mark_yken() {
                            break 'lab1;
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab6: {
                    if !self.r_mark_cAsInA() {
                        break 'lab6;
                    }
                    'lab7: {
                        let mut v_3 = self.env.limit - self.env.cursor;
                        'lab8: {
                            if !self.r_mark_sUnUz() {
                                break 'lab8;
                            }
                            break 'lab7;
                        }
                        self.env.cursor = self.env.limit - v_3;
                        'lab9: {
                            if !self.r_mark_lAr() {
                                break 'lab9;
                            }
                            break 'lab7;
                        }
                        self.env.cursor = self.env.limit - v_3;
                        'lab10: {
                            if !self.r_mark_yUm() {
                                break 'lab10;
                            }
                            break 'lab7;
                        }
                        self.env.cursor = self.env.limit - v_3;
                        'lab11: {
                            if !self.r_mark_sUn() {
                                break 'lab11;
                            }
                            break 'lab7;
                        }
                        self.env.cursor = self.env.limit - v_3;
                        'lab12: {
                            if !self.r_mark_yUz() {
                                break 'lab12;
                            }
                            break 'lab7;
                        }
                        self.env.cursor = self.env.limit - v_3;
                    }
                    if !self.r_mark_ymUs_() {
                        break 'lab6;
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab13: {
                    if !self.r_mark_lAr() {
                        break 'lab13;
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_del();
                    let mut v_4 = self.env.limit - self.env.cursor;
                    'lab14: {
                        self.env.ket = self.env.cursor;
                        'lab15: {
                            let mut v_5 = self.env.limit - self.env.cursor;
                            'lab16: {
                                if !self.r_mark_DUr() {
                                    break 'lab16;
                                }
                                break 'lab15;
                            }
                            self.env.cursor = self.env.limit - v_5;
                            'lab17: {
                                if !self.r_mark_yDU() {
                                    break 'lab17;
                                }
                                break 'lab15;
                            }
                            self.env.cursor = self.env.limit - v_5;
                            'lab18: {
                                if !self.r_mark_ysA() {
                                    break 'lab18;
                                }
                                break 'lab15;
                            }
                            self.env.cursor = self.env.limit - v_5;
                            if !self.r_mark_ymUs_() {
                                self.env.cursor = self.env.limit - v_4;
                                break 'lab14;
                            }
                        }
                    }
                    self.b_continue_stemming_noun_suffixes = false;
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab19: {
                    if !self.r_mark_nUz() {
                        break 'lab19;
                    }
                    'lab20: {
                        let mut v_6 = self.env.limit - self.env.cursor;
                        'lab21: {
                            if !self.r_mark_yDU() {
                                break 'lab21;
                            }
                            break 'lab20;
                        }
                        self.env.cursor = self.env.limit - v_6;
                        if !self.r_mark_ysA() {
                            break 'lab19;
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab22: {
                    'lab23: {
                        let mut v_7 = self.env.limit - self.env.cursor;
                        'lab24: {
                            if !self.r_mark_sUnUz() {
                                break 'lab24;
                            }
                            break 'lab23;
                        }
                        self.env.cursor = self.env.limit - v_7;
                        'lab25: {
                            if !self.r_mark_yUz() {
                                break 'lab25;
                            }
                            break 'lab23;
                        }
                        self.env.cursor = self.env.limit - v_7;
                        'lab26: {
                            if !self.r_mark_sUn() {
                                break 'lab26;
                            }
                            break 'lab23;
                        }
                        self.env.cursor = self.env.limit - v_7;
                        if !self.r_mark_yUm() {
                            break 'lab22;
                        }
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_del();
                    let mut v_8 = self.env.limit - self.env.cursor;
                    'lab27: {
                        self.env.ket = self.env.cursor;
                        if !self.r_mark_ymUs_() {
                            self.env.cursor = self.env.limit - v_8;
                            break 'lab27;
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                if !self.r_mark_DUr() {
                    return false;
                }
                self.env.bra = self.env.cursor;
                self.env.slice_del();
                let mut v_9 = self.env.limit - self.env.cursor;
                'lab28: {
                    self.env.ket = self.env.cursor;
                    'lab29: {
                        let mut v_10 = self.env.limit - self.env.cursor;
                        'lab30: {
                            if !self.r_mark_sUnUz() {
                                break 'lab30;
                            }
                            break 'lab29;
                        }
                        self.env.cursor = self.env.limit - v_10;
                        'lab31: {
                            if !self.r_mark_lAr() {
                                break 'lab31;
                            }
                            break 'lab29;
                        }
                        self.env.cursor = self.env.limit - v_10;
                        'lab32: {
                            if !self.r_mark_yUm() {
                                break 'lab32;
                            }
                            break 'lab29;
                        }
                        self.env.cursor = self.env.limit - v_10;
                        'lab33: {
                            if !self.r_mark_sUn() {
                                break 'lab33;
                            }
                            break 'lab29;
                        }
                        self.env.cursor = self.env.limit - v_10;
                        'lab34: {
                            if !self.r_mark_yUz() {
                                break 'lab34;
                            }
                            break 'lab29;
                        }
                        self.env.cursor = self.env.limit - v_10;
                    }
                    if !self.r_mark_ymUs_() {
                        self.env.cursor = self.env.limit - v_9;
                        break 'lab28;
                    }
                }
            }
            self.env.bra = self.env.cursor;
            self.env.slice_del();
            return true;
        }
        fn r_stem_suffix_chain_before_ki(&mut self) -> bool {
            self.env.ket = self.env.cursor;
            if !self.r_mark_ki() {
                return false;
            }
            'lab0: {
                let mut v_1 = self.env.limit - self.env.cursor;
                'lab1: {
                    if !self.r_mark_DA() {
                        break 'lab1;
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_del();
                    let mut v_2 = self.env.limit - self.env.cursor;
                    'lab2: {
                        self.env.ket = self.env.cursor;
                        'lab3: {
                            let mut v_3 = self.env.limit - self.env.cursor;
                            'lab4: {
                                if !self.r_mark_lAr() {
                                    break 'lab4;
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                let mut v_4 = self.env.limit - self.env.cursor;
                                'lab5: {
                                    if !self.r_stem_suffix_chain_before_ki() {
                                        self.env.cursor = self.env.limit - v_4;
                                        break 'lab5;
                                    }
                                }
                                break 'lab3;
                            }
                            self.env.cursor = self.env.limit - v_3;
                            if !self.r_mark_possessives() {
                                self.env.cursor = self.env.limit - v_2;
                                break 'lab2;
                            }
                            self.env.bra = self.env.cursor;
                            self.env.slice_del();
                            let mut v_5 = self.env.limit - self.env.cursor;
                            'lab6: {
                                self.env.ket = self.env.cursor;
                                if !self.r_mark_lAr() {
                                    self.env.cursor = self.env.limit - v_5;
                                    break 'lab6;
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                if !self.r_stem_suffix_chain_before_ki() {
                                    self.env.cursor = self.env.limit - v_5;
                                    break 'lab6;
                                }
                            }
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab7: {
                    if !self.r_mark_nUn() {
                        break 'lab7;
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_del();
                    let mut v_6 = self.env.limit - self.env.cursor;
                    'lab8: {
                        self.env.ket = self.env.cursor;
                        'lab9: {
                            let mut v_7 = self.env.limit - self.env.cursor;
                            'lab10: {
                                if !self.r_mark_lArI() {
                                    break 'lab10;
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                break 'lab9;
                            }
                            self.env.cursor = self.env.limit - v_7;
                            'lab11: {
                                self.env.ket = self.env.cursor;
                                'lab12: {
                                    let mut v_8 = self.env.limit - self.env.cursor;
                                    'lab13: {
                                        if !self.r_mark_possessives() {
                                            break 'lab13;
                                        }
                                        break 'lab12;
                                    }
                                    self.env.cursor = self.env.limit - v_8;
                                    if !self.r_mark_sU() {
                                        break 'lab11;
                                    }
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                let mut v_9 = self.env.limit - self.env.cursor;
                                'lab14: {
                                    self.env.ket = self.env.cursor;
                                    if !self.r_mark_lAr() {
                                        self.env.cursor = self.env.limit - v_9;
                                        break 'lab14;
                                    }
                                    self.env.bra = self.env.cursor;
                                    self.env.slice_del();
                                    if !self.r_stem_suffix_chain_before_ki() {
                                        self.env.cursor = self.env.limit - v_9;
                                        break 'lab14;
                                    }
                                }
                                break 'lab9;
                            }
                            self.env.cursor = self.env.limit - v_7;
                            if !self.r_stem_suffix_chain_before_ki() {
                                self.env.cursor = self.env.limit - v_6;
                                break 'lab8;
                            }
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                if !self.r_mark_ndA() {
                    return false;
                }
                'lab15: {
                    let mut v_10 = self.env.limit - self.env.cursor;
                    'lab16: {
                        if !self.r_mark_lArI() {
                            break 'lab16;
                        }
                        self.env.bra = self.env.cursor;
                        self.env.slice_del();
                        break 'lab15;
                    }
                    self.env.cursor = self.env.limit - v_10;
                    'lab17: {
                        if !self.r_mark_sU() {
                            break 'lab17;
                        }
                        self.env.bra = self.env.cursor;
                        self.env.slice_del();
                        let mut v_11 = self.env.limit - self.env.cursor;
                        'lab18: {
                            self.env.ket = self.env.cursor;
                            if !self.r_mark_lAr() {
                                self.env.cursor = self.env.limit - v_11;
                                break 'lab18;
                            }
                            self.env.bra = self.env.cursor;
                            self.env.slice_del();
                            if !self.r_stem_suffix_chain_before_ki() {
                                self.env.cursor = self.env.limit - v_11;
                                break 'lab18;
                            }
                        }
                        break 'lab15;
                    }
                    self.env.cursor = self.env.limit - v_10;
                    if !self.r_stem_suffix_chain_before_ki() {
                        return false;
                    }
                }
            }
            return true;
        }
        fn r_stem_noun_suffixes(&mut self) -> bool {
            'lab0: {
                let mut v_1 = self.env.limit - self.env.cursor;
                'lab1: {
                    self.env.ket = self.env.cursor;
                    if !self.r_mark_lAr() {
                        break 'lab1;
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_del();
                    let mut v_2 = self.env.limit - self.env.cursor;
                    'lab2: {
                        if !self.r_stem_suffix_chain_before_ki() {
                            self.env.cursor = self.env.limit - v_2;
                            break 'lab2;
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab3: {
                    self.env.ket = self.env.cursor;
                    if !self.r_mark_ncA() {
                        break 'lab3;
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_del();
                    let mut v_3 = self.env.limit - self.env.cursor;
                    'lab4: {
                        'lab5: {
                            let mut v_4 = self.env.limit - self.env.cursor;
                            'lab6: {
                                self.env.ket = self.env.cursor;
                                if !self.r_mark_lArI() {
                                    break 'lab6;
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                break 'lab5;
                            }
                            self.env.cursor = self.env.limit - v_4;
                            'lab7: {
                                self.env.ket = self.env.cursor;
                                'lab8: {
                                    let mut v_5 = self.env.limit - self.env.cursor;
                                    'lab9: {
                                        if !self.r_mark_possessives() {
                                            break 'lab9;
                                        }
                                        break 'lab8;
                                    }
                                    self.env.cursor = self.env.limit - v_5;
                                    if !self.r_mark_sU() {
                                        break 'lab7;
                                    }
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                let mut v_6 = self.env.limit - self.env.cursor;
                                'lab10: {
                                    self.env.ket = self.env.cursor;
                                    if !self.r_mark_lAr() {
                                        self.env.cursor = self.env.limit - v_6;
                                        break 'lab10;
                                    }
                                    self.env.bra = self.env.cursor;
                                    self.env.slice_del();
                                    if !self.r_stem_suffix_chain_before_ki() {
                                        self.env.cursor = self.env.limit - v_6;
                                        break 'lab10;
                                    }
                                }
                                break 'lab5;
                            }
                            self.env.cursor = self.env.limit - v_4;
                            self.env.ket = self.env.cursor;
                            if !self.r_mark_lAr() {
                                self.env.cursor = self.env.limit - v_3;
                                break 'lab4;
                            }
                            self.env.bra = self.env.cursor;
                            self.env.slice_del();
                            if !self.r_stem_suffix_chain_before_ki() {
                                self.env.cursor = self.env.limit - v_3;
                                break 'lab4;
                            }
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab11: {
                    self.env.ket = self.env.cursor;
                    'lab12: {
                        let mut v_7 = self.env.limit - self.env.cursor;
                        'lab13: {
                            if !self.r_mark_ndA() {
                                break 'lab13;
                            }
                            break 'lab12;
                        }
                        self.env.cursor = self.env.limit - v_7;
                        if !self.r_mark_nA() {
                            break 'lab11;
                        }
                    }
                    'lab14: {
                        let mut v_8 = self.env.limit - self.env.cursor;
                        'lab15: {
                            if !self.r_mark_lArI() {
                                break 'lab15;
                            }
                            self.env.bra = self.env.cursor;
                            self.env.slice_del();
                            break 'lab14;
                        }
                        self.env.cursor = self.env.limit - v_8;
                        'lab16: {
                            if !self.r_mark_sU() {
                                break 'lab16;
                            }
                            self.env.bra = self.env.cursor;
                            self.env.slice_del();
                            let mut v_9 = self.env.limit - self.env.cursor;
                            'lab17: {
                                self.env.ket = self.env.cursor;
                                if !self.r_mark_lAr() {
                                    self.env.cursor = self.env.limit - v_9;
                                    break 'lab17;
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                if !self.r_stem_suffix_chain_before_ki() {
                                    self.env.cursor = self.env.limit - v_9;
                                    break 'lab17;
                                }
                            }
                            break 'lab14;
                        }
                        self.env.cursor = self.env.limit - v_8;
                        if !self.r_stem_suffix_chain_before_ki() {
                            break 'lab11;
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab18: {
                    self.env.ket = self.env.cursor;
                    'lab19: {
                        let mut v_10 = self.env.limit - self.env.cursor;
                        'lab20: {
                            if !self.r_mark_ndAn() {
                                break 'lab20;
                            }
                            break 'lab19;
                        }
                        self.env.cursor = self.env.limit - v_10;
                        if !self.r_mark_nU() {
                            break 'lab18;
                        }
                    }
                    'lab21: {
                        let mut v_11 = self.env.limit - self.env.cursor;
                        'lab22: {
                            if !self.r_mark_sU() {
                                break 'lab22;
                            }
                            self.env.bra = self.env.cursor;
                            self.env.slice_del();
                            let mut v_12 = self.env.limit - self.env.cursor;
                            'lab23: {
                                self.env.ket = self.env.cursor;
                                if !self.r_mark_lAr() {
                                    self.env.cursor = self.env.limit - v_12;
                                    break 'lab23;
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                if !self.r_stem_suffix_chain_before_ki() {
                                    self.env.cursor = self.env.limit - v_12;
                                    break 'lab23;
                                }
                            }
                            break 'lab21;
                        }
                        self.env.cursor = self.env.limit - v_11;
                        if !self.r_mark_lArI() {
                            break 'lab18;
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab24: {
                    self.env.ket = self.env.cursor;
                    if !self.r_mark_DAn() {
                        break 'lab24;
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_del();
                    let mut v_13 = self.env.limit - self.env.cursor;
                    'lab25: {
                        self.env.ket = self.env.cursor;
                        'lab26: {
                            let mut v_14 = self.env.limit - self.env.cursor;
                            'lab27: {
                                if !self.r_mark_possessives() {
                                    break 'lab27;
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                let mut v_15 = self.env.limit - self.env.cursor;
                                'lab28: {
                                    self.env.ket = self.env.cursor;
                                    if !self.r_mark_lAr() {
                                        self.env.cursor = self.env.limit - v_15;
                                        break 'lab28;
                                    }
                                    self.env.bra = self.env.cursor;
                                    self.env.slice_del();
                                    if !self.r_stem_suffix_chain_before_ki() {
                                        self.env.cursor = self.env.limit - v_15;
                                        break 'lab28;
                                    }
                                }
                                break 'lab26;
                            }
                            self.env.cursor = self.env.limit - v_14;
                            'lab29: {
                                if !self.r_mark_lAr() {
                                    break 'lab29;
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                let mut v_16 = self.env.limit - self.env.cursor;
                                'lab30: {
                                    if !self.r_stem_suffix_chain_before_ki() {
                                        self.env.cursor = self.env.limit - v_16;
                                        break 'lab30;
                                    }
                                }
                                break 'lab26;
                            }
                            self.env.cursor = self.env.limit - v_14;
                            if !self.r_stem_suffix_chain_before_ki() {
                                self.env.cursor = self.env.limit - v_13;
                                break 'lab25;
                            }
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab31: {
                    self.env.ket = self.env.cursor;
                    'lab32: {
                        let mut v_17 = self.env.limit - self.env.cursor;
                        'lab33: {
                            if !self.r_mark_nUn() {
                                break 'lab33;
                            }
                            break 'lab32;
                        }
                        self.env.cursor = self.env.limit - v_17;
                        if !self.r_mark_ylA() {
                            break 'lab31;
                        }
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_del();
                    let mut v_18 = self.env.limit - self.env.cursor;
                    'lab34: {
                        'lab35: {
                            let mut v_19 = self.env.limit - self.env.cursor;
                            'lab36: {
                                self.env.ket = self.env.cursor;
                                if !self.r_mark_lAr() {
                                    break 'lab36;
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                if !self.r_stem_suffix_chain_before_ki() {
                                    break 'lab36;
                                }
                                break 'lab35;
                            }
                            self.env.cursor = self.env.limit - v_19;
                            'lab37: {
                                self.env.ket = self.env.cursor;
                                'lab38: {
                                    let mut v_20 = self.env.limit - self.env.cursor;
                                    'lab39: {
                                        if !self.r_mark_possessives() {
                                            break 'lab39;
                                        }
                                        break 'lab38;
                                    }
                                    self.env.cursor = self.env.limit - v_20;
                                    if !self.r_mark_sU() {
                                        break 'lab37;
                                    }
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                let mut v_21 = self.env.limit - self.env.cursor;
                                'lab40: {
                                    self.env.ket = self.env.cursor;
                                    if !self.r_mark_lAr() {
                                        self.env.cursor = self.env.limit - v_21;
                                        break 'lab40;
                                    }
                                    self.env.bra = self.env.cursor;
                                    self.env.slice_del();
                                    if !self.r_stem_suffix_chain_before_ki() {
                                        self.env.cursor = self.env.limit - v_21;
                                        break 'lab40;
                                    }
                                }
                                break 'lab35;
                            }
                            self.env.cursor = self.env.limit - v_19;
                            if !self.r_stem_suffix_chain_before_ki() {
                                self.env.cursor = self.env.limit - v_18;
                                break 'lab34;
                            }
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab41: {
                    self.env.ket = self.env.cursor;
                    if !self.r_mark_lArI() {
                        break 'lab41;
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_del();
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab42: {
                    if !self.r_stem_suffix_chain_before_ki() {
                        break 'lab42;
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                'lab43: {
                    self.env.ket = self.env.cursor;
                    'lab44: {
                        let mut v_22 = self.env.limit - self.env.cursor;
                        'lab45: {
                            if !self.r_mark_DA() {
                                break 'lab45;
                            }
                            break 'lab44;
                        }
                        self.env.cursor = self.env.limit - v_22;
                        'lab46: {
                            if !self.r_mark_yU() {
                                break 'lab46;
                            }
                            break 'lab44;
                        }
                        self.env.cursor = self.env.limit - v_22;
                        if !self.r_mark_yA() {
                            break 'lab43;
                        }
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_del();
                    let mut v_23 = self.env.limit - self.env.cursor;
                    'lab47: {
                        self.env.ket = self.env.cursor;
                        'lab48: {
                            let mut v_24 = self.env.limit - self.env.cursor;
                            'lab49: {
                                if !self.r_mark_possessives() {
                                    break 'lab49;
                                }
                                self.env.bra = self.env.cursor;
                                self.env.slice_del();
                                let mut v_25 = self.env.limit - self.env.cursor;
                                'lab50: {
                                    self.env.ket = self.env.cursor;
                                    if !self.r_mark_lAr() {
                                        self.env.cursor = self.env.limit - v_25;
                                        break 'lab50;
                                    }
                                }
                                break 'lab48;
                            }
                            self.env.cursor = self.env.limit - v_24;
                            if !self.r_mark_lAr() {
                                self.env.cursor = self.env.limit - v_23;
                                break 'lab47;
                            }
                        }
                        self.env.bra = self.env.cursor;
                        self.env.slice_del();
                        self.env.ket = self.env.cursor;
                        if !self.r_stem_suffix_chain_before_ki() {
                            self.env.cursor = self.env.limit - v_23;
                            break 'lab47;
                        }
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_1;
                self.env.ket = self.env.cursor;
                'lab51: {
                    let mut v_26 = self.env.limit - self.env.cursor;
                    'lab52: {
                        if !self.r_mark_possessives() {
                            break 'lab52;
                        }
                        break 'lab51;
                    }
                    self.env.cursor = self.env.limit - v_26;
                    if !self.r_mark_sU() {
                        return false;
                    }
                }
                self.env.bra = self.env.cursor;
                self.env.slice_del();
                let mut v_27 = self.env.limit - self.env.cursor;
                'lab53: {
                    self.env.ket = self.env.cursor;
                    if !self.r_mark_lAr() {
                        self.env.cursor = self.env.limit - v_27;
                        break 'lab53;
                    }
                    self.env.bra = self.env.cursor;
                    self.env.slice_del();
                    if !self.r_stem_suffix_chain_before_ki() {
                        self.env.cursor = self.env.limit - v_27;
                        break 'lab53;
                    }
                }
            }
            return true;
        }
        fn r_post_process_last_consonants(&mut self) -> bool {
            let mut among_var;
            self.env.ket = self.env.cursor;
            among_var = self.env.find_among_b(A_23);
            if among_var == 0 {
                return false;
            }
            self.env.bra = self.env.cursor;
            match among_var {
                1 => {
                    self.env.slice_from("p");
                }
                2 => {
                    self.env.slice_from("\u{00E7}");
                }
                3 => {
                    self.env.slice_from("t");
                }
                4 => {
                    self.env.slice_from("k");
                }
                _ => {}
            }
            return true;
        }
        fn r_append_U_to_stems_ending_with_d_or_g(&mut self) -> bool {
            let mut v_1 = self.env.limit - self.env.cursor;
            'lab0: {
                let mut v_2 = self.env.limit - self.env.cursor;
                'lab1: {
                    if !(self.env.eq_s_b("d")) {
                        break 'lab1;
                    }
                    break 'lab0;
                }
                self.env.cursor = self.env.limit - v_2;
                if !(self.env.eq_s_b("g")) {
                    return false;
                }
            }
            self.env.cursor = self.env.limit - v_1;
            'lab2: {
                let mut v_3 = self.env.limit - self.env.cursor;
                'lab3: {
                    let mut v_4 = self.env.limit - self.env.cursor;
                    'golab4: loop {
                        let mut v_5 = self.env.limit - self.env.cursor;
                        'lab5: {
                            if !(self.env.in_grouping_b(G_VOWEL, 97, 305)) {
                                break 'lab5;
                            }
                            self.env.cursor = self.env.limit - v_5;
                            break 'golab4;
                        }
                        self.env.cursor = self.env.limit - v_5;
                        if self.env.cursor <= self.env.limit_backward {
                            break 'lab3;
                        }
                        self.env.cursor -= 1;
                    }
                    'lab6: {
                        let mut v_6 = self.env.limit - self.env.cursor;
                        'lab7: {
                            if !(self.env.eq_s_b("a")) {
                                break 'lab7;
                            }
                            break 'lab6;
                        }
                        self.env.cursor = self.env.limit - v_6;
                        if !(self.env.eq_s_b("\u{0131}")) {
                            break 'lab3;
                        }
                    }
                    self.env.cursor = self.env.limit - v_4;
                    {
                        let mut c = self.env.cursor;
                        self.env
                            .insert(self.env.cursor, self.env.cursor, "\u{0131}");
                        self.env.cursor = c;
                    }
                    break 'lab2;
                }
                self.env.cursor = self.env.limit - v_3;
                'lab8: {
                    let mut v_7 = self.env.limit - self.env.cursor;
                    'golab9: loop {
                        let mut v_8 = self.env.limit - self.env.cursor;
                        'lab10: {
                            if !(self.env.in_grouping_b(G_VOWEL, 97, 305)) {
                                break 'lab10;
                            }
                            self.env.cursor = self.env.limit - v_8;
                            break 'golab9;
                        }
                        self.env.cursor = self.env.limit - v_8;
                        if self.env.cursor <= self.env.limit_backward {
                            break 'lab8;
                        }
                        self.env.cursor -= 1;
                    }
                    'lab11: {
                        let mut v_9 = self.env.limit - self.env.cursor;
                        'lab12: {
                            if !(self.env.eq_s_b("e")) {
                                break 'lab12;
                            }
                            break 'lab11;
                        }
                        self.env.cursor = self.env.limit - v_9;
                        if !(self.env.eq_s_b("i")) {
                            break 'lab8;
                        }
                    }
                    self.env.cursor = self.env.limit - v_7;
                    {
                        let mut c = self.env.cursor;
                        self.env.insert(self.env.cursor, self.env.cursor, "i");
                        self.env.cursor = c;
                    }
                    break 'lab2;
                }
                self.env.cursor = self.env.limit - v_3;
                'lab13: {
                    let mut v_10 = self.env.limit - self.env.cursor;
                    'golab14: loop {
                        let mut v_11 = self.env.limit - self.env.cursor;
                        'lab15: {
                            if !(self.env.in_grouping_b(G_VOWEL, 97, 305)) {
                                break 'lab15;
                            }
                            self.env.cursor = self.env.limit - v_11;
                            break 'golab14;
                        }
                        self.env.cursor = self.env.limit - v_11;
                        if self.env.cursor <= self.env.limit_backward {
                            break 'lab13;
                        }
                        self.env.cursor -= 1;
                    }
                    'lab16: {
                        let mut v_12 = self.env.limit - self.env.cursor;
                        'lab17: {
                            if !(self.env.eq_s_b("o")) {
                                break 'lab17;
                            }
                            break 'lab16;
                        }
                        self.env.cursor = self.env.limit - v_12;
                        if !(self.env.eq_s_b("u")) {
                            break 'lab13;
                        }
                    }
                    self.env.cursor = self.env.limit - v_10;
                    {
                        let mut c = self.env.cursor;
                        self.env.insert(self.env.cursor, self.env.cursor, "u");
                        self.env.cursor = c;
                    }
                    break 'lab2;
                }
                self.env.cursor = self.env.limit - v_3;
                let mut v_13 = self.env.limit - self.env.cursor;
                'golab18: loop {
                    let mut v_14 = self.env.limit - self.env.cursor;
                    'lab19: {
                        if !(self.env.in_grouping_b(G_VOWEL, 97, 305)) {
                            break 'lab19;
                        }
                        self.env.cursor = self.env.limit - v_14;
                        break 'golab18;
                    }
                    self.env.cursor = self.env.limit - v_14;
                    if self.env.cursor <= self.env.limit_backward {
                        return false;
                    }
                    self.env.cursor -= 1;
                }
                'lab20: {
                    let mut v_15 = self.env.limit - self.env.cursor;
                    'lab21: {
                        if !(self.env.eq_s_b("\u{00F6}")) {
                            break 'lab21;
                        }
                        break 'lab20;
                    }
                    self.env.cursor = self.env.limit - v_15;
                    if !(self.env.eq_s_b("\u{00FC}")) {
                        return false;
                    }
                }
                self.env.cursor = self.env.limit - v_13;
                {
                    let mut c = self.env.cursor;
                    self.env
                        .insert(self.env.cursor, self.env.cursor, "\u{00FC}");
                    self.env.cursor = c;
                }
            }
            return true;
        }
        fn r_is_reserved_word(&mut self) -> bool {
            if !(self.env.eq_s_b("ad")) {
                return false;
            }
            let mut v_1 = self.env.limit - self.env.cursor;
            'lab0: {
                if !(self.env.eq_s_b("soy")) {
                    self.env.cursor = self.env.limit - v_1;
                    break 'lab0;
                }
            }
            if self.env.cursor > self.env.limit_backward {
                return false;
            }
            return true;
        }
        fn r_more_than_one_syllable_word(&mut self) -> bool {
            let mut v_1 = self.env.cursor;
            {
                let mut v_2 = 2;
                'wloop0: loop {
                    let mut v_3 = self.env.cursor;
                    'lab0: {
                        'golab1: loop {
                            'lab2: {
                                if !(self.env.in_grouping(G_VOWEL, 97, 305)) {
                                    break 'lab2;
                                }
                                break 'golab1;
                            }
                            if self.env.cursor >= self.env.limit {
                                break 'lab0;
                            }
                            self.env.cursor += 1;
                        }
                        v_2 -= 1;
                        continue 'wloop0;
                    }
                    self.env.cursor = v_3;
                    break 'wloop0;
                }
                if v_2 > 0 {
                    return false;
                }
            }
            self.env.cursor = v_1;
            return true;
        }
        fn r_postlude(&mut self) -> bool {
            self.env.limit_backward = self.env.cursor;
            self.env.cursor = self.env.limit;
            {
                let mut v_1 = self.env.limit - self.env.cursor;
                'lab0: {
                    if !self.r_is_reserved_word() {
                        break 'lab0;
                    }
                    return false;
                }
                self.env.cursor = self.env.limit - v_1;
            }
            let mut v_2 = self.env.limit - self.env.cursor;
            self.r_append_U_to_stems_ending_with_d_or_g();
            self.env.cursor = self.env.limit - v_2;
            let mut v_3 = self.env.limit - self.env.cursor;
            self.r_post_process_last_consonants();
            self.env.cursor = self.env.limit - v_3;
            self.env.cursor = self.env.limit_backward;
            return true;
        }
        fn stem(&mut self) -> bool {
            if !self.r_more_than_one_syllable_word() {
                return false;
            }
            self.env.limit_backward = self.env.cursor;
            self.env.cursor = self.env.limit;
            let mut v_1 = self.env.limit - self.env.cursor;
            self.r_stem_nominal_verb_suffixes();
            self.env.cursor = self.env.limit - v_1;
            if !(self.b_continue_stemming_noun_suffixes) {
                return false;
            }
            let mut v_2 = self.env.limit - self.env.cursor;
            self.r_stem_noun_suffixes();
            self.env.cursor = self.env.limit - v_2;
            self.env.cursor = self.env.limit_backward;
            if !self.r_postlude() {
                return false;
            }
            return true;
        }
    }
    pub(super) fn stem(word: &str) -> String {
        let mut st = State {
            env: Env::new(word),
            b_continue_stemming_noun_suffixes: false,
        };
        st.stem();
        st.env.into_string()
    }
}

pub fn armenian(word: &str) -> Option<String> {
    let out = armenian::stem(word);
    if out == word { None } else { Some(out) }
}

pub fn basque(word: &str) -> Option<String> {
    let out = basque::stem(word);
    if out == word { None } else { Some(out) }
}

pub fn catalan(word: &str) -> Option<String> {
    let out = catalan::stem(word);
    if out == word { None } else { Some(out) }
}

pub fn danish(word: &str) -> Option<String> {
    let out = danish::stem(word);
    if out == word { None } else { Some(out) }
}

pub fn finnish(word: &str) -> Option<String> {
    let out = finnish::stem(word);
    if out == word { None } else { Some(out) }
}

pub fn hungarian(word: &str) -> Option<String> {
    let out = hungarian::stem(word);
    if out == word { None } else { Some(out) }
}

pub fn irish(word: &str) -> Option<String> {
    let out = irish::stem(word);
    if out == word { None } else { Some(out) }
}

pub fn norwegian(word: &str) -> Option<String> {
    let out = norwegian::stem(word);
    if out == word { None } else { Some(out) }
}

pub fn romanian(word: &str) -> Option<String> {
    let out = romanian::stem(word);
    if out == word { None } else { Some(out) }
}

pub fn turkish(word: &str) -> Option<String> {
    let out = turkish::stem(word);
    if out == word { None } else { Some(out) }
}
