use shakmaty::{ByRole, Chess, Position as _};

pub type Eval = i16;

#[must_use]
pub fn evaluate(position: &Chess) -> Eval {
    material_count(position)
}

fn material_count(position: &Chess) -> Eval {
    count(position.board().material_side(position.turn()))
        - count(position.board().material_side(position.turn().other()))
}

fn count(byrole: ByRole<u8>) -> Eval {
    Eval::from(byrole.pawn) * 100
        + Eval::from(byrole.knight) * 300
        + Eval::from(byrole.bishop) * 300
        + Eval::from(byrole.rook) * 500
        + Eval::from(byrole.queen) * 900
}

pub const EVAL_INFINITY: Eval = 30_000;
