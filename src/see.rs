use crate::evaluate::Eval;
use arrayvec::ArrayVec;
use shakmaty::{
    Bitboard, Chess, Color, Move, Piece, Position, Rank, Role, Square,
    attacks::{bishop_attacks, king_attacks, knight_attacks, pawn_attacks, rook_attacks},
};

pub fn static_exchange_evaluation(position: &Chess, capture: Move) -> Eval {
    let target_square = capture.to();

    let initial_capture = capture.capture().unwrap();
    let initial_color = position.turn();

    let mut blockers = position.board().occupied() ^ Bitboard::from_square(capture.from().unwrap());

    if capture.is_en_passant() {
        let captured_square =
            Square::from_coords(target_square.file(), capture.from().unwrap().rank());

        blockers ^= Bitboard::from_square(captured_square);
    }

    let mut attackers =
        king_attacks(target_square) & blockers & position.board().by_role(Role::King)
            | knight_attacks(target_square) & blockers & position.board().by_role(Role::Knight)
            | rook_attacks(target_square, blockers)
                & blockers
                & (position.board().by_role(Role::Rook) | position.board().by_role(Role::Queen))
            | bishop_attacks(target_square, blockers)
                & blockers
                & (position.board().by_role(Role::Bishop) | position.board().by_role(Role::Queen))
            | pawn_attacks(Color::Black, target_square)
                & blockers
                & position.board().by_piece(Piece {
                    color: Color::White,
                    role: Role::Pawn,
                })
            | pawn_attacks(Color::White, target_square)
                & blockers
                & position.board().by_piece(Piece {
                    color: Color::Black,
                    role: Role::Pawn,
                });

    let mut target_role = position.board().role_at(capture.from().unwrap()).unwrap();
    let mut color = initial_color.other();

    let mut gains = ArrayVec::<_, 32>::new();

    let mut first_gain = role_value(initial_capture);

    if let Some(promotion) = capture.promotion() {
        first_gain += role_value(promotion) - role_value(Role::Pawn);
        target_role = promotion;
    }

    gains.push(first_gain);

    let promotion_rank = matches!(target_square.rank(), Rank::First | Rank::Eighth);

    'exchange: loop {
        for attacker_role in [
            Role::Pawn,
            Role::Knight,
            Role::Bishop,
            Role::Rook,
            Role::Queen,
            Role::King,
        ] {
            let our_attackers = attackers
                & position.board().by_piece(Piece {
                    color,
                    role: attacker_role,
                });

            if let Some(attacker_square) = our_attackers.first() {
                let mut gain = role_value(target_role);
                let mut piece_on_target = attacker_role;

                if attacker_role == Role::Pawn && promotion_rank {
                    gain += role_value(Role::Queen) - role_value(Role::Pawn);
                    piece_on_target = Role::Queen;
                }

                gains.push(gain);

                if target_role == Role::King {
                    break;
                }

                blockers ^= Bitboard::from_square(attacker_square);
                attackers ^= Bitboard::from_square(attacker_square);

                target_role = piece_on_target;

                if matches!(attacker_role, Role::Rook | Role::Queen) {
                    attackers |= rook_attacks(target_square, blockers)
                        & blockers
                        & (position.board().by_role(Role::Rook)
                            | position.board().by_role(Role::Queen));
                }

                if matches!(attacker_role, Role::Pawn | Role::Bishop | Role::Queen) {
                    attackers |= bishop_attacks(target_square, blockers)
                        & blockers
                        & (position.board().by_role(Role::Bishop)
                            | position.board().by_role(Role::Queen));
                }

                color = color.other();

                continue 'exchange;
            }
        }

        while gains.len() > 1 {
            let forced = gains.len() == 2;

            let their_gain = gains.pop().unwrap();
            let our_gain = gains.last_mut().unwrap();

            *our_gain -= their_gain;

            if !forced && *our_gain < 0 {
                *our_gain = 0;
            }
        }

        return gains.pop().unwrap();
    }
}

fn role_value(role: Role) -> Eval {
    match role {
        Role::Pawn => 100,
        Role::Knight => 320,
        Role::Bishop => 330,
        Role::Rook => 500,
        Role::Queen => 900,
        Role::King => 20_000,
    }
}
