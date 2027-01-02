use crate::{
    EngineReport,
    evaluate::{EVAL_INFINITY, Eval, evaluate},
    see::static_exchange_evaluation,
    transposition_table::{Entry, Flag, TranspositionTable},
    uci::{SearchRestrictions, TimeRestriction},
};
use core::time::Duration;
use crossbeam_channel::{Receiver, Sender};
use shakmaty::{Chess, Color, EnPassantMode, Move, Position as _, Role, zobrist::Zobrist64};
use std::{
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::Instant,
};

pub enum EngineToSearch {
    Start(SearchMode),
    Stop,
    Quit,
}

#[derive(Debug)]
pub enum SearchToEngine {
    BestMove(Move),
    Summary {
        depth: u8,
        seldepth: u8,
        time: Duration,
        cp: Eval,
        nodes: u64,
        nps: u64,
        hashfull: u16,
        pv: Vec<Move>,
    },
}

#[derive(Debug, Default)]
pub struct Search {
    handle: Option<JoinHandle<()>>,
    control_tx: Option<Sender<EngineToSearch>>,
}

impl Search {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn init(
        &mut self,
        report_tx: Sender<EngineReport>,
        position: Arc<Mutex<Chess>>,
        history: Arc<Mutex<History>>,
        transposition_table: Arc<Mutex<TranspositionTable>>,
    ) {
        let (control_tx, control_rx) = crossbeam_channel::unbounded();

        let handle = std::thread::spawn(move || {
            let mut quit = false;
            let mut halt = true;

            while !quit {
                let cmd = control_rx.recv().unwrap();

                let mut search_mode = None;

                match cmd {
                    EngineToSearch::Start(sm) => {
                        search_mode = Some(sm);
                        halt = false;
                    }
                    EngineToSearch::Stop => halt = true,
                    EngineToSearch::Quit => quit = true,
                }

                if !halt && !quit {
                    let mut refs = SearchRefs {
                        position: &mut position.lock().unwrap(),
                        control_rx: &control_rx,
                        report_tx: &report_tx,
                        search_mode: &search_mode.unwrap(),
                        search_state: &mut SearchState::default(),
                        history: &mut history.lock().unwrap(),
                        transposition_table: &mut transposition_table.lock().unwrap(),
                    };

                    let (best_move, terminate) = iterative_deepening(&mut refs);

                    let report = SearchToEngine::BestMove(best_move);
                    report_tx.send(EngineReport::Search(report)).unwrap();

                    if let Some(terminate) = terminate {
                        match terminate {
                            SearchTerminate::Stop => {
                                halt = true;
                            }
                            SearchTerminate::Quit => {
                                halt = true;
                                quit = true;
                            }
                        }
                    }
                }
            }
        });

        self.handle = Some(handle);
        self.control_tx = Some(control_tx);
    }

    pub fn send(&self, cmd: EngineToSearch) {
        if let Some(tx) = &self.control_tx {
            tx.send(cmd).unwrap();
        }
    }
}

fn iterative_deepening(refs: &mut SearchRefs) -> (Move, Option<SearchTerminate>) {
    let mut best_move = None;
    let mut root_pv = Vec::new();
    let mut depth = 1;
    let mut stop = false;

    refs.transposition_table.new_search();

    if let Some(TimeRestriction::GameTime(gametime)) = &refs.search_mode.time_restriction {
        let (clock, increment) = match refs.position.turn() {
            Color::White => (gametime.white_time, gametime.white_increment),
            Color::Black => (gametime.black_time, gametime.black_increment),
        };

        let available = clock.saturating_sub(Duration::from_millis(50));

        let moves = gametime
            .moves_to_go
            .filter(|&m| m > 0)
            .map_or(20, u32::from);

        let base = available / moves + increment * 3 / 4;

        // never risk more than 80% of the clock on one move
        let hard = (base * 3)
            .min(available * 4 / 5)
            .max(Duration::from_millis(1));

        let soft = (base * 3 / 5).min(hard);

        refs.search_state.soft_time = soft;
        refs.search_state.allocated_time = hard;
    }

    refs.search_state.start_time = Some(Instant::now());

    while depth <= 128 && !stop {
        refs.search_state.depth = depth;

        let eval = negamax(
            refs,
            &mut root_pv,
            depth,
            -EVAL_INFINITY,
            EVAL_INFINITY,
            NodeType::Root,
        );

        check_terminate(refs);

        if refs.search_state.terminate.is_none() {
            if !root_pv.is_empty() {
                best_move = root_pv.first().copied();
            }

            let elapsed = refs.search_state.start_time.unwrap().elapsed();

            let nps = (refs.search_state.nodes as f64 / elapsed.as_secs_f64()) as u64;

            let report = SearchToEngine::Summary {
                depth,
                seldepth: refs.search_state.seldepth,
                time: elapsed,
                cp: eval,
                nodes: refs.search_state.nodes,
                nps,
                hashfull: refs.transposition_table.hash_full(),
                pv: root_pv.clone(),
            };

            refs.report_tx.send(EngineReport::Search(report)).unwrap();

            depth += 1;
        }

        let is_time_up = match refs.search_mode.time_restriction {
            Some(TimeRestriction::GameTime(_)) => {
                refs.search_state.start_time.unwrap().elapsed() >= refs.search_state.soft_time
            }
            _ => false,
        };

        if is_time_up || refs.search_state.terminate.is_some() {
            stop = true;
        }
    }

    (
        best_move.unwrap_or_else(|| *refs.position.legal_moves().first().unwrap()),
        refs.search_state.terminate,
    )
}

fn negamax(
    refs: &mut SearchRefs,
    pv: &mut Vec<Move>,
    mut depth: u8,
    mut alpha: Eval,
    beta: Eval,
    node_type: NodeType,
) -> Eval {
    debug_assert!(alpha < beta);

    if refs.search_state.nodes.is_multiple_of(0x2000) {
        check_terminate(refs);
    }

    if refs.search_state.terminate.is_some() {
        return 0;
    }

    refs.search_state.nodes += 1;

    let in_check = refs.position.is_check();

    if in_check {
        depth += 1;
    }

    if depth == 0 {
        return quiescence(refs, pv, alpha, beta);
    }

    let (tt_value, tt_move) = if let Some(data) = refs
        .transposition_table
        .probe(refs.position.zobrist_hash(EnPassantMode::Legal))
    {
        let tt_result = data.get(depth, refs.search_state.ply, alpha, beta);

        (
            tt_result.0,
            tt_result
                .1
                .and_then(|mv| mv.unpack().to_move(refs.position).ok()),
        )
    } else {
        (None, None)
    };

    if let Some(tt_value) = tt_value
        && !matches!(node_type, NodeType::Root | NodeType::Pv)
    {
        return tt_value;
    }

    let static_eval = tt_value
        .filter(|tt_value| *tt_value < (EVAL_INFINITY - 256) && *tt_value > (256 - EVAL_INFINITY))
        .unwrap_or_else(|| evaluate(refs.position));

    let our_sliding_pieces = refs.position.board().by_color(refs.position.turn())
        & (refs.position.board().by_role(Role::Knight)
            | refs.position.board().by_role(Role::Bishop)
            | refs.position.board().by_role(Role::Rook)
            | refs.position.board().by_role(Role::Queen));

    let do_nmp = depth >= 3
        && !in_check
        && static_eval >= beta
        && our_sliding_pieces.any()
        && !refs.search_state.after_null_move;

    if node_type == NodeType::Other
        && do_nmp
        && let Ok(null_move_position) = refs.position.clone().swap_turn()
    {
        let old_pos = core::mem::replace(refs.position, null_move_position);

        refs.search_state.ply += 1;

        refs.history.add_position(refs.position);

        refs.search_state.after_null_move = true;

        let eval_score = -negamax(
            refs,
            &mut Vec::new(),
            depth - 3,
            -beta,
            -beta + 1,
            NodeType::Other,
        );

        unmake_move(refs, old_pos);

        refs.search_state.after_null_move = false;

        if refs.search_state.terminate.is_some() {
            return 0;
        }

        if eval_score >= beta {
            return if eval_score > EVAL_INFINITY - 256 {
                beta
            } else {
                eval_score
            };
        }
    }

    refs.search_state.after_null_move = false;

    let mut moves = refs.position.legal_moves();

    order_moves(refs, &mut moves, tt_move);

    let mut hash_flag = Flag::Alpha;
    let mut best_move = None;
    let mut best_score = -EVAL_INFINITY - 1;

    let no_moves = moves.is_empty();

    for (move_idx, legal) in moves.into_iter().rev().enumerate() {
        let old_pos = make_move(refs, legal);

        let mut node_pv = Vec::new();

        let mut eval_score = 0;

        let child_node_type = if move_idx == 0 && node_type != NodeType::Other {
            NodeType::Pv
        } else {
            NodeType::Other
        };

        if !is_draw(refs) {
            if child_node_type == NodeType::Pv {
                eval_score = -negamax(
                    refs,
                    &mut node_pv,
                    depth - 1,
                    -beta,
                    -alpha,
                    child_node_type,
                );
            } else {
                let reduce = depth >= 3
                    && move_idx >= 3
                    && !in_check
                    && !legal.is_capture()
                    && !legal.is_promotion()
                    && !refs.position.is_check();

                let reduction = u8::from(reduce);

                eval_score = -negamax(
                    refs,
                    &mut node_pv,
                    depth - 1 - reduction,
                    -alpha - 1,
                    -alpha,
                    child_node_type,
                );

                if reduction > 0 && eval_score > alpha {
                    eval_score = -negamax(
                        refs,
                        &mut node_pv,
                        depth - 1,
                        -alpha - 1,
                        -alpha,
                        child_node_type,
                    );
                }

                if (eval_score > alpha) && (eval_score < beta) {
                    eval_score =
                        -negamax(refs, &mut node_pv, depth - 1, -beta, -alpha, NodeType::Pv);
                }
            }
        };

        unmake_move(refs, old_pos);

        if refs.search_state.terminate.is_some() {
            return 0;
        }

        if eval_score > best_score {
            best_score = eval_score;
            best_move = Some(legal);

            if eval_score >= beta {
                hash_flag = Flag::Beta;

                if !legal.is_capture() {
                    refs.search_state
                        .killer_moves
                        .store(legal, refs.search_state.ply);
                }

                break;
            }

            if eval_score > alpha {
                hash_flag = Flag::Exact;

                alpha = eval_score;

                pv.clear();
                pv.push(legal);
                pv.append(&mut node_pv);
            }
        }
    }

    if no_moves {
        if in_check {
            -EVAL_INFINITY + refs.search_state.ply as Eval
        } else {
            0
        }
    } else {
        refs.transposition_table.insert(Entry::new(
            refs.position.zobrist_hash(EnPassantMode::Legal),
            depth,
            refs.search_state.ply,
            hash_flag,
            best_score,
            best_move.unwrap(),
        ));

        best_score
    }
}

fn quiescence(refs: &mut SearchRefs, pv: &mut Vec<Move>, mut alpha: Eval, beta: Eval) -> Eval {
    if refs.search_state.nodes.is_multiple_of(0x2000) {
        check_terminate(refs);
    }

    if refs.search_state.terminate.is_some() {
        return 0;
    }

    refs.search_state.nodes += 1;

    let in_check = refs.position.is_check();

    let mut best_score = if in_check {
        -EVAL_INFINITY + refs.search_state.ply as Eval
    } else {
        evaluate(refs.position)
    };

    if best_score >= beta {
        return best_score;
    }

    if best_score > alpha {
        alpha = best_score;
    }

    let mut moves = if in_check {
        refs.position.legal_moves()
    } else {
        refs.position.capture_moves()
    };

    order_moves(refs, &mut moves, None);

    for legal in moves.into_iter().rev() {
        if !in_check && static_exchange_evaluation(refs.position, legal) < 0 {
            continue;
        }

        let old_pos = make_move(refs, legal);

        let mut node_pv = Vec::new();

        let eval_score = if in_check && is_draw(refs) {
            0
        } else {
            -quiescence(refs, &mut node_pv, -beta, -alpha)
        };

        unmake_move(refs, old_pos);

        if refs.search_state.terminate.is_some() {
            return 0;
        }

        if eval_score > best_score {
            best_score = eval_score;
        }

        if eval_score >= beta {
            break;
        }

        if eval_score > alpha {
            alpha = eval_score;

            pv.clear();
            pv.push(legal);
            pv.append(&mut node_pv);
        }
    }

    best_score
}

fn order_moves(refs: &mut SearchRefs, moves: &mut [Move], tt_move: Option<Move>) {
    moves.sort_by_cached_key(|mv| {
        if let Some(tt_move) = tt_move
            && *mv == tt_move
        {
            MoveScore::Pv
        } else if mv.promotion() == Some(Role::Queen) {
            MoveScore::QueenPromotion
        } else if mv.promotion().is_some() {
            MoveScore::UnderPromotion
        } else if mv.is_capture() && !mv.is_en_passant() {
            let see_eval = static_exchange_evaluation(refs.position, *mv);

            if see_eval >= 0 {
                MoveScore::WinningCapture(see_eval)
            } else {
                MoveScore::LosingCapture(see_eval)
            }
        } else {
            for killer in refs.search_state.killer_moves.0[refs.search_state.ply as usize].0 {
                if killer == Some(*mv) {
                    return MoveScore::Killer;
                }
            }

            MoveScore::NonCapture
        }
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum MoveScore {
    UnderPromotion,
    LosingCapture(Eval),
    NonCapture,
    Killer,
    WinningCapture(Eval),
    QueenPromotion,
    Pv,
}

fn is_draw(refs: &mut SearchRefs) -> bool {
    refs.position.is_insufficient_material()
        || refs.history.is_threefold_repetition(refs.position)
        || (refs.position.halfmoves() >= 100 && !refs.position.is_checkmate())
}

fn make_move(refs: &mut SearchRefs, legal: Move) -> Chess {
    let old_pos = refs.position.clone();

    refs.position.play_unchecked(legal);

    refs.search_state.ply += 1;

    refs.history.add_position(refs.position);

    if refs.search_state.ply > refs.search_state.seldepth {
        refs.search_state.seldepth = refs.search_state.ply;
    }

    old_pos
}

fn unmake_move(refs: &mut SearchRefs, old_pos: Chess) {
    refs.search_state.ply -= 1;

    refs.history.remove_position();

    *refs.position = old_pos;
}

fn check_terminate(refs: &mut SearchRefs) {
    if let Ok(cmd) = refs.control_rx.try_recv() {
        match cmd {
            EngineToSearch::Start(_) => {}
            EngineToSearch::Stop => refs.search_state.terminate = Some(SearchTerminate::Stop),
            EngineToSearch::Quit => refs.search_state.terminate = Some(SearchTerminate::Quit),
        }
    }

    match refs.search_mode.time_restriction {
        Some(TimeRestriction::Ponder) => todo!(),
        Some(TimeRestriction::Infinite) => {}
        Some(TimeRestriction::MoveTime(movetime)) => {
            if refs.search_state.start_time.unwrap().elapsed() > movetime {
                refs.search_state.terminate = Some(SearchTerminate::Stop);
            }
        }
        Some(TimeRestriction::GameTime(_))
            if refs.search_state.start_time.unwrap().elapsed()
                > refs.search_state.allocated_time =>
        {
            refs.search_state.terminate = Some(SearchTerminate::Stop);
        }
        Some(TimeRestriction::GameTime(_)) => {}
        None => {}
    }

    if let Some(depth) = refs.search_mode.search_restrictions.depth
        && refs.search_state.depth > depth
    {
        refs.search_state.terminate = Some(SearchTerminate::Stop);
    }

    if let Some(nodes) = refs.search_mode.search_restrictions.nodes
        && refs.search_state.nodes > nodes
    {
        refs.search_state.terminate = Some(SearchTerminate::Stop);
    }
}

#[derive(Debug)]
struct SearchRefs<'a> {
    position: &'a mut Chess,
    control_rx: &'a Receiver<EngineToSearch>,
    report_tx: &'a Sender<EngineReport>,
    search_mode: &'a SearchMode,
    search_state: &'a mut SearchState,
    history: &'a mut History,
    transposition_table: &'a mut TranspositionTable,
}

#[derive(Clone, Debug, Default)]
pub struct History {
    positions: Vec<HistoryEntry>,
}

impl History {
    pub fn add_position(&mut self, position: &Chess) {
        let hash = position.zobrist_hash(EnPassantMode::Legal);

        self.positions.push(HistoryEntry { hash });
    }

    pub fn remove_position(&mut self) {
        self.positions.pop();
    }

    pub fn is_threefold_repetition(&self, position: &Chess) -> bool {
        let hash = position.zobrist_hash(EnPassantMode::Legal);

        self.positions
            .iter()
            .rev()
            .take(position.halfmoves() as usize + 1)
            .step_by(2)
            .filter(|p| p.hash == hash)
            .count()
            >= 3
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeType {
    Root,
    Pv,
    Other,
}

#[derive(Clone, Copy, Debug)]
pub struct HistoryEntry {
    hash: Zobrist64,
}

#[derive(Debug)]
pub struct SearchMode {
    pub time_restriction: Option<TimeRestriction>,
    pub search_restrictions: SearchRestrictions,
}

#[derive(Debug, Default)]
struct SearchState {
    nodes: u64,
    ply: u8,
    depth: u8,
    seldepth: u8,
    terminate: Option<SearchTerminate>,
    start_time: Option<Instant>,
    soft_time: Duration,
    allocated_time: Duration,
    killer_moves: KillerTable,
    after_null_move: bool,
}

const NUM_KILLER_MOVES: usize = 2;

#[derive(Clone, Copy, Debug)]
struct KillerTable([KillerEntry; u8::MAX as usize]);

impl KillerTable {
    fn store(&mut self, mv: Move, ply: u8) {
        let killers = &mut self.0[ply as usize];

        let existing_index = killers.0.into_iter().position(|killer| killer == Some(mv));

        let free_index = existing_index.unwrap_or(NUM_KILLER_MOVES - 1);

        for i in (1..=free_index).rev() {
            killers.0[i] = killers.0[i - 1];
        }

        killers.0[0] = Some(mv);
    }
}

impl Default for KillerTable {
    fn default() -> Self {
        Self([Default::default(); u8::MAX as usize])
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct KillerEntry([Option<Move>; NUM_KILLER_MOVES]);

#[derive(Clone, Copy, Debug)]
enum SearchTerminate {
    Stop,
    Quit,
}
