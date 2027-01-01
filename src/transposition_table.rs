use crate::evaluate::{EVAL_INFINITY, Eval};
use assert_size::assert_size;
use shakmaty::{CastlingMode, Move, packed::PackedUciMove, zobrist::Zobrist64};

#[derive(Debug)]
pub struct TranspositionTable {
    table: Box<[Bucket]>,
    used_entries: usize,
    total_entries: usize,
    generation: u8,
}

impl TranspositionTable {
    pub fn new(mbs: usize) -> Self {
        let bytes = mbs * 1024 * 1024;
        let total_buckets = bytes / core::mem::size_of::<Bucket>();

        debug_assert!(u32::try_from(total_buckets).is_ok());
        let table = vec![Bucket::default(); total_buckets];

        Self {
            table: table.into_boxed_slice(),
            used_entries: 0,
            total_entries: total_buckets * Bucket::ENTRIES,
            generation: 0,
        }
    }

    pub fn new_search(&mut self) {
        self.generation = (self.generation + 1) % 64;
    }

    pub fn insert(&mut self, mut entry: Entry) {
        if self.table.is_empty() {
            return;
        }

        entry.gen_flag |= self.generation << 2;

        let index = self.hash_idx(entry.key);

        self.table[index].store(entry, self.generation, &mut self.used_entries);
    }

    pub fn probe(&self, key: Zobrist64) -> Option<&Entry> {
        if self.table.is_empty() {
            return None;
        }

        let index = self.hash_idx(key);

        self.table[index]
            .entries
            .iter()
            .find(|&entry| entry.key == key)
    }

    // pub fn resize(&mut self, mb_size: usize) {
    //     *self = Self::new(mb_size);
    // }

    pub fn clear(&mut self) {
        for bucket in &mut self.table {
            for entry in &mut bucket.entries {
                *entry = Entry::default();
            }
        }

        self.used_entries = 0;
    }

    pub fn hash_full(&self) -> u16 {
        if self.table.is_empty() {
            0
        } else {
            ((self.used_entries as f64 / self.total_entries as f64) * 1000f64).floor() as u16
        }
    }

    fn hash_idx(&self, key: Zobrist64) -> usize {
        (((key.0 & 0xffff_ffff) * self.table.len() as u64) >> u32::BITS) as usize
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Bucket {
    entries: [Entry; Self::ENTRIES],
}

impl Bucket {
    const ENTRIES: usize = 64 / core::mem::size_of::<Entry>();

    fn store(&mut self, entry: Entry, generation: u8, used_entries: &mut usize) {
        let index = self
            .entries
            .iter()
            .position(|e| !e.is_empty() && e.key == entry.key)
            .or_else(|| self.entries.iter().position(Entry::is_empty))
            .unwrap_or_else(|| {
                (0..Self::ENTRIES)
                    .min_by_key(|&i| self.entries[i].value(generation))
                    .unwrap()
            });

        if self.entries[index].is_empty() {
            *used_entries += 1;
        }

        self.entries[index] = entry;
    }
}

assert_size!(Bucket, 64);
assert_size!(Entry, 16);

#[derive(Copy, Clone, Debug, Default)]
pub struct Entry {
    key: Zobrist64,
    depth: u8,
    /// bits 0-1: flag (0 = empty), bits 2-7: generation
    gen_flag: u8,
    score: Eval,
    best_move: Option<PackedUciMove>,
}

impl Entry {
    pub fn new(
        key: Zobrist64,
        depth: u8,
        ply: u8,
        flag: Flag,
        score: Eval,
        best_move: Move,
    ) -> Self {
        Self {
            key,
            depth,
            gen_flag: flag as u8,
            score: score_seen_from_node(score, ply),
            best_move: Some(PackedUciMove::pack(
                best_move.to_uci(CastlingMode::Standard),
            )),
        }
    }

    pub fn get(
        &self,
        depth: u8,
        ply: u8,
        alpha: Eval,
        beta: Eval,
    ) -> (Option<Eval>, Option<PackedUciMove>) {
        let mut value = None;

        if self.depth >= depth {
            let tt_score = score_seen_from_root(self.score, ply);

            let usable = match self.gen_flag & 0b11 {
                1 => true,
                2 => tt_score <= alpha,
                3 => tt_score >= beta,
                _ => false,
            };

            if usable {
                value = Some(tt_score);
            }
        }

        (value, self.best_move)
    }

    fn value(&self, generation: u8) -> i16 {
        let age = generation.wrapping_sub(self.gen_flag >> 2) % 64;
        i16::from(self.depth) - 4 * i16::from(age)
    }

    fn is_empty(&self) -> bool {
        self.gen_flag & 0b11 == 0
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Flag {
    Exact = 1,
    Alpha,
    Beta,
}

fn score_seen_from_node(score: Eval, ply: u8) -> Eval {
    let is_mate_for_us = score > EVAL_INFINITY - 256;
    let is_mate_against_us = score < 256 - EVAL_INFINITY;

    if is_mate_for_us {
        return score + ply as Eval;
    }

    if is_mate_against_us {
        return score - ply as Eval;
    }

    score
}

fn score_seen_from_root(score: Eval, ply: u8) -> Eval {
    let is_mate_for_us = score > EVAL_INFINITY - 256;
    let is_mate_against_us = score < 256 - EVAL_INFINITY;

    if is_mate_for_us {
        return score - ply as Eval;
    }

    if is_mate_against_us {
        return score + ply as Eval;
    }

    score
}
