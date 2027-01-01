use crate::{
    EngineReport,
    evaluate::{EVAL_INFINITY, Eval},
    search::History,
};
use core::{error::Error, str::FromStr, time::Duration};
use crossbeam_channel::Sender;
use shakmaty::{CastlingMode, Chess, Move, Position, Setup, fen::Fen, uci::UciMove};
use std::thread::JoinHandle;
use vampirc_uci::{UciInfoAttribute, UciMessage, UciTimeControl};

pub enum EngineToUci {
    Identify,
    Ready,
    Quit,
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

#[derive(Debug)]
pub enum UciToEngine {
    Uci,
    Debug(bool),
    IsReady,
    Register,
    Position(Chess, History),
    SetOption { name: String, value: Option<String> },
    UciNewGame,
    Stop,
    PonderHit,
    Quit,
    Go(Option<TimeRestriction>, SearchRestrictions),
    Error(String),
}

#[derive(Clone, Copy, Debug)]
pub enum TimeRestriction {
    Ponder,
    Infinite,
    MoveTime(Duration),
    GameTime(GameTime),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SearchRestrictions {
    pub depth: Option<u8>,
    pub nodes: Option<u64>,
}

#[derive(Debug, Default)]
pub struct Uci {
    report_handle: Option<JoinHandle<()>>,
    control_handle: Option<JoinHandle<()>>,
    control_tx: Option<Sender<EngineToUci>>,
}

impl Uci {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn init(&mut self, report_tx: Sender<EngineReport>) {
        self.report_thread(report_tx);
        self.control_thread();
    }

    pub fn send(&self, msg: EngineToUci) {
        if let Some(tx) = &self.control_tx {
            tx.send(msg).unwrap();
        }
    }

    fn report_thread(&mut self, report_tx: Sender<EngineReport>) {
        let mut incoming_data = String::new();

        let report_handle = std::thread::spawn(move || {
            let mut quit = false;

            while !quit {
                let bytes = std::io::stdin().read_line(&mut incoming_data).unwrap();

                if bytes == 0 {
                    report_tx
                        .send(EngineReport::Uci(UciToEngine::Quit))
                        .unwrap();
                    break;
                }

                let msgs = vampirc_uci::parse_with_unknown(&incoming_data);

                for msg in msgs {
                    let report = match Self::handle_msg(msg) {
                        Ok(report) => report,
                        Err(err) => {
                            report_tx
                                .send(EngineReport::Uci(UciToEngine::Error(err.to_string())))
                                .unwrap();

                            continue;
                        }
                    };

                    if matches!(report, UciToEngine::Quit) {
                        quit = true;
                    }

                    report_tx.send(EngineReport::Uci(report)).unwrap();
                }

                incoming_data.clear();
            }
        });

        self.report_handle = Some(report_handle);
    }

    fn handle_msg(msg: UciMessage) -> Result<UciToEngine, Box<dyn Error>> {
        match msg {
            UciMessage::Uci => Ok(UciToEngine::Uci),

            UciMessage::Debug(debug) => Ok(UciToEngine::Debug(debug)),

            UciMessage::IsReady => Ok(UciToEngine::IsReady),

            UciMessage::Register {
                later: _,
                name: _,
                code: _,
            } => Ok(UciToEngine::Register),

            UciMessage::Position {
                startpos,
                fen,
                moves,
            } => {
                let setup = if startpos {
                    Ok(Setup::initial())
                } else {
                    Fen::from_str(fen.ok_or("no fen provided")?.as_str()).map(Fen::into_setup)
                }?;

                let mut position: Chess = setup.position(CastlingMode::Standard).unwrap();
                let mut history = History::default();

                history.add_position(&position);

                for mv in moves {
                    let parsed_move = UciMove::from_ascii(mv.to_string().as_bytes())?
                        .to_move(&position)
                        .unwrap();

                    position = position.play(parsed_move).map_err(|err| err.to_string())?;
                    history.add_position(&position);
                }

                Ok(UciToEngine::Position(position, history))
            }

            UciMessage::SetOption { name, value } => Ok(UciToEngine::SetOption { name, value }),

            UciMessage::UciNewGame => Ok(UciToEngine::UciNewGame),

            UciMessage::Stop => Ok(UciToEngine::Stop),

            UciMessage::PonderHit => Ok(UciToEngine::PonderHit),

            UciMessage::Quit => Ok(UciToEngine::Quit),

            UciMessage::Go {
                time_control,
                search_control,
            } => {
                let search_restrictions = search_control
                    .map(|search_control| SearchRestrictions {
                        depth: search_control.depth,
                        nodes: search_control.nodes,
                    })
                    .unwrap_or_default();

                let time_restriction = time_control.map(|time_control| match time_control {
                    UciTimeControl::Ponder => TimeRestriction::Ponder,
                    UciTimeControl::Infinite => TimeRestriction::Infinite,
                    UciTimeControl::TimeLeft {
                        white_time,
                        black_time,
                        white_increment,
                        black_increment,
                        moves_to_go,
                    } => TimeRestriction::GameTime(GameTime {
                        white_time: white_time.unwrap().to_std().unwrap(),
                        black_time: black_time.unwrap().to_std().unwrap(),
                        white_increment: white_increment.unwrap_or_default().to_std().unwrap(),
                        black_increment: black_increment.unwrap_or_default().to_std().unwrap(),
                        moves_to_go,
                    }),
                    UciTimeControl::MoveTime(time_delta) => {
                        TimeRestriction::MoveTime(time_delta.to_std().unwrap())
                    }
                });

                Ok(UciToEngine::Go(time_restriction, search_restrictions))
            }

            UciMessage::Unknown(_text, maybe_error) => Err(maybe_error
                .map_or_else(|| "unknown command".into(), |err| err.to_string())
                .into()),

            UciMessage::Id { .. }
            | UciMessage::UciOk
            | UciMessage::ReadyOk
            | UciMessage::BestMove { .. }
            | UciMessage::CopyProtection(_)
            | UciMessage::Registration(_)
            | UciMessage::Option(_)
            | UciMessage::Info(_) => Err("unexpected command".into()),
        }
    }

    fn control_thread(&mut self) {
        let (control_tx, control_rx) = crossbeam_channel::unbounded();

        let control_handle = std::thread::spawn(move || {
            let mut quit = false;

            while !quit {
                let msg = control_rx.recv().unwrap();

                match msg {
                    EngineToUci::Identify => {
                        println!("{}", UciMessage::id_name("puppydog"));
                        println!("{}", UciMessage::id_author("skycloudd"));

                        println!("{}", UciMessage::UciOk);
                    }
                    EngineToUci::Ready => println!("{}", UciMessage::ReadyOk),
                    EngineToUci::Quit => quit = true,
                    EngineToUci::BestMove(bestmove) => {
                        println!("bestmove {}", bestmove.to_uci(CastlingMode::Standard));
                    }
                    EngineToUci::Summary {
                        depth,
                        seldepth,
                        time,
                        cp,
                        nodes,
                        nps,
                        hashfull,
                        pv,
                    } => {
                        let score = if cp.abs() > EVAL_INFINITY - 256 {
                            let mate_in_plies = EVAL_INFINITY - cp.abs();
                            let sign = cp.signum();

                            let mate_in_moves = mate_in_plies / 2 + mate_in_plies % 2;

                            UciInfoAttribute::from_mate((mate_in_moves * sign).try_into().unwrap())
                        } else {
                            UciInfoAttribute::from_centipawns(cp.into())
                        };

                        println!(
                            "{}{}",
                            UciMessage::Info(vec![
                                UciInfoAttribute::Depth(depth),
                                UciInfoAttribute::SelDepth(seldepth),
                                UciInfoAttribute::Time(
                                    vampirc_uci::Duration::from_std(time).unwrap()
                                ),
                                score,
                                UciInfoAttribute::Nodes(nodes),
                                UciInfoAttribute::Nps(nps),
                                UciInfoAttribute::HashFull(hashfull),
                            ]),
                            if pv.is_empty() {
                                String::new()
                            } else {
                                format!(
                                    " pv {}",
                                    pv.iter()
                                        .map(|mv| mv.to_uci(CastlingMode::Standard).to_string())
                                        .collect::<Vec<_>>()
                                        .join(" ")
                                )
                            }
                        );
                    }
                }
            }
        });

        self.control_handle = Some(control_handle);
        self.control_tx = Some(control_tx);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct GameTime {
    pub white_time: Duration,
    pub black_time: Duration,
    pub white_increment: Duration,
    pub black_increment: Duration,
    pub moves_to_go: Option<u8>,
}
