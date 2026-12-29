use crate::{
    EngineReport,
    evaluate::{EVAL_INFINITY, Eval, evaluate},
    uci::GameTime,
};
use core::time::Duration;
use crossbeam_channel::{Receiver, Sender};
use shakmaty::{Chess, Color, KnownOutcome, Move, Position as _};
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

    pub fn init(&mut self, report_tx: Sender<EngineReport>, position: Arc<Mutex<Chess>>) {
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

    if let SearchMode::GameTime(gametime) = &refs.search_mode {
        let (clock, increment) = match refs.position.turn() {
            Color::White => (gametime.white_time, gametime.white_increment),
            Color::Black => (gametime.black_time, gametime.black_increment),
        };

        let time = gametime.moves_to_go.map_or_else(
            || clock / 20,
            |mtg| {
                if mtg == 0 {
                    clock
                } else {
                    clock / u32::from(mtg)
                }
            },
        );

        let time_slice = (time + increment)
            .checked_sub(Duration::from_millis(100))
            .unwrap();

        refs.search_state.allocated_time = time_slice;
    }

    refs.search_state.start_time = Some(Instant::now());

    while depth <= 128 && !stop {
        refs.search_state.depth = depth;

        let eval = negamax(refs, &mut root_pv, depth, -EVAL_INFINITY, EVAL_INFINITY);

        check_terminate(refs);

        if refs.search_state.terminate.is_none() {
            if !root_pv.is_empty() {
                best_move = root_pv.first().copied();
            }

            let elapsed = refs.search_state.start_time.unwrap().elapsed();

            #[allow(
                clippy::cast_precision_loss,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss
            )]
            let nps = (refs.search_state.nodes as f64 / elapsed.as_secs_f64()) as u64;

            let report = SearchToEngine::Summary {
                depth,
                seldepth: refs.search_state.seldepth,
                time: elapsed,
                cp: eval,
                nodes: refs.search_state.nodes,
                nps,
                pv: root_pv.clone(),
            };

            refs.report_tx.send(EngineReport::Search(report)).unwrap();

            depth += 1;
        }

        let is_time_up = match refs.search_mode {
            SearchMode::GameTime(_) => {
                refs.search_state.start_time.unwrap().elapsed()
                    >= refs.search_state.allocated_time.mul_f32(0.7)
            }
            _ => false,
        };

        if is_time_up || refs.search_state.terminate.is_some() {
            stop = true;
        }
    }

    (best_move.unwrap(), refs.search_state.terminate)
}

fn negamax(
    refs: &mut SearchRefs,
    pv: &mut Vec<Move>,
    mut depth: u8,
    mut alpha: Eval,
    beta: Eval,
) -> Eval {
    debug_assert!(alpha < beta);

    if refs.search_state.nodes.is_multiple_of(0xffff) {
        check_terminate(refs);
    }

    if refs.search_state.terminate.is_some() {
        return 0;
    }

    refs.search_state.nodes += 1;

    if refs.position.is_check() {
        depth += 1;
    }

    if depth == 0 {
        return quiescence(refs, pv, alpha, beta);
    }

    let moves = refs.position.legal_moves();

    for legal in moves {
        let old_pos = make_move(refs, legal);

        let mut node_pv = Vec::new();

        let eval_score = if refs.position.outcome().is_draw() {
            0
        } else {
            -negamax(refs, &mut node_pv, depth - 1, -beta, -alpha)
        };

        unmake_move(refs, old_pos);

        if eval_score >= beta {
            return beta;
        }

        if eval_score > alpha {
            alpha = eval_score;

            pv.clear();
            pv.push(legal);
            pv.append(&mut node_pv);
        }
    }

    match refs.position.outcome() {
        shakmaty::Outcome::Known(KnownOutcome::Decisive { .. }) => {
            -EVAL_INFINITY + Eval::from(refs.search_state.ply)
        }
        shakmaty::Outcome::Known(KnownOutcome::Draw) => 0,
        shakmaty::Outcome::Unknown => alpha,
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

    let mut best_value = evaluate(refs.position, refs.search_state.ply);

    if best_value >= beta {
        return beta;
    }

    if best_value > alpha {
        alpha = best_value;
    }

    let moves = refs.position.capture_moves();

    for legal in moves {
        let old_pos = make_move(refs, legal);

        let mut node_pv = Vec::new();

        let eval_score = -quiescence(refs, &mut node_pv, -beta, -alpha);

        unmake_move(refs, old_pos);

        if eval_score >= beta {
            return eval_score;
        }

        if eval_score > best_value {
            best_value = eval_score;
        }

        if eval_score > alpha {
            alpha = eval_score;

            pv.clear();
            pv.push(legal);
            pv.append(&mut node_pv);
        }
    }

    best_value
}

fn make_move(refs: &mut SearchRefs, legal: Move) -> Chess {
    let old_pos = refs.position.clone();

    refs.position.play_unchecked(legal);

    refs.search_state.ply += 1;

    if refs.search_state.ply > refs.search_state.seldepth {
        refs.search_state.seldepth = refs.search_state.ply;
    }

    old_pos
}

const fn unmake_move(refs: &mut SearchRefs, old_pos: Chess) {
    refs.search_state.ply -= 1;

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

    match refs.search_mode {
        SearchMode::Infinite => {}
        SearchMode::MoveTime(movetime) => {
            if &refs.search_state.start_time.unwrap().elapsed() > movetime {
                refs.search_state.terminate = Some(SearchTerminate::Stop);
            }
        }
        SearchMode::GameTime(_) => {
            if refs.search_state.start_time.unwrap().elapsed() > refs.search_state.allocated_time {
                refs.search_state.terminate = Some(SearchTerminate::Stop);
            }
        }
        SearchMode::Depth(search_depth) => {
            if refs.search_state.depth > *search_depth {
                refs.search_state.terminate = Some(SearchTerminate::Stop);
            }
        }
    }
}

#[derive(Debug)]
struct SearchRefs<'a> {
    position: &'a mut Chess,
    control_rx: &'a Receiver<EngineToSearch>,
    report_tx: &'a Sender<EngineReport>,
    search_mode: &'a SearchMode,
    search_state: &'a mut SearchState,
}

#[derive(Debug)]
pub enum SearchMode {
    Infinite,
    MoveTime(Duration),
    GameTime(GameTime),
    Depth(u8),
}

#[derive(Debug, Default)]
struct SearchState {
    nodes: u64,
    ply: u8,
    depth: u8,
    seldepth: u8,
    terminate: Option<SearchTerminate>,
    start_time: Option<Instant>,
    allocated_time: core::time::Duration,
}

#[derive(Clone, Copy, Debug)]
enum SearchTerminate {
    Stop,
    Quit,
}
