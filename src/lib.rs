use crate::{search::History, transposition_table::TranspositionTable};
use search::{EngineToSearch, Search, SearchMode, SearchToEngine};
use shakmaty::Chess;
use std::sync::{Arc, Mutex};
use uci::{EngineToUci, Uci, UciToEngine};

mod evaluate;
mod search;
mod see;
mod transposition_table;
mod uci;

#[derive(Debug)]
pub struct Engine {
    uci: Uci,
    search: Search,
    quit: bool,
    debug: bool,
}

impl Engine {
    #[must_use]
    pub fn new() -> Self {
        Self {
            uci: Uci::new(),
            search: Search::new(),
            quit: false,
            debug: false,
        }
    }

    pub fn main_loop(&mut self) {
        let (report_tx, report_rx) = crossbeam_channel::unbounded();

        let position = Arc::new(Mutex::new(Chess::new()));
        let history = Arc::new(Mutex::new(History::default()));
        let transposition_table = Arc::new(Mutex::new(TranspositionTable::new(16)));

        self.uci.init(report_tx.clone());

        self.search.init(
            report_tx,
            Arc::clone(&position),
            Arc::clone(&history),
            Arc::clone(&transposition_table),
        );

        while !self.quit {
            match report_rx.recv().unwrap() {
                EngineReport::Uci(uci_report) => match uci_report {
                    UciToEngine::Uci => self.uci.send(EngineToUci::Identify),
                    UciToEngine::Debug(debug) => self.debug = debug,
                    UciToEngine::IsReady => self.uci.send(EngineToUci::Ready),
                    UciToEngine::Register => {
                        eprintln!("warning: register not supported");
                    }
                    UciToEngine::Position(new_position, new_history) => {
                        *position.lock().unwrap() = new_position;
                        *history.lock().unwrap() = new_history;
                    }
                    UciToEngine::SetOption { name: _, value: _ } => {}
                    UciToEngine::UciNewGame => {
                        *position.lock().unwrap() = Chess::new();
                        *history.lock().unwrap() = History::default();
                        transposition_table.lock().unwrap().clear();
                    }
                    UciToEngine::Stop => self.search.send(EngineToSearch::Stop),
                    UciToEngine::PonderHit => {
                        eprintln!("warning: ponderhit not supported");
                    }
                    UciToEngine::Quit => self.quit(),
                    UciToEngine::Go(time_restriction, search_restrictions) => {
                        self.search.send(EngineToSearch::Start(SearchMode {
                            time_restriction,
                            search_restrictions,
                        }))
                    }
                    UciToEngine::Error(error) => {
                        eprintln!("uci error: {error}");
                    }
                },
                EngineReport::Search(search_report) => match search_report {
                    SearchToEngine::BestMove(bestmove) => {
                        self.uci.send(EngineToUci::BestMove(bestmove));
                    }
                    search::SearchToEngine::Summary {
                        depth,
                        seldepth,
                        time,
                        cp,
                        nodes,
                        nps,
                        hashfull,
                        pv,
                    } => self.uci.send(EngineToUci::Summary {
                        depth,
                        seldepth,
                        time,
                        cp,
                        nodes,
                        nps,
                        hashfull,
                        pv,
                    }),
                },
            }
        }
    }

    fn quit(&mut self) {
        self.uci.send(EngineToUci::Quit);
        self.search.send(EngineToSearch::Quit);

        self.quit = true;
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
pub enum EngineReport {
    Uci(UciToEngine),
    Search(SearchToEngine),
}
