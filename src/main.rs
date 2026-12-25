#![allow(long_running_const_eval)]
#![allow(unused)]

mod board;
mod constants;
mod functions;
mod qol;
mod tt;

use board::*;
use constants::*;
use functions::*;
use qol::*;

use core::num;
use rand::prelude::*;
use rayon::prelude::*;
use std::env;
use std::env::args;
use std::fs;
use std::io::{self, BufRead};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use std::time::Instant;
use vampirc_uci::{parse_one, UciMessage, UciTimeControl};

use crate::tt::TT;

include!(concat!(env!("OUT_DIR"), "/tables.rs"));

fn main() {
    start_uci();
    // debug();
    // launch_perft();
}

// helpful debug function to debug specific positions
fn debug() {
    let mut state = State::from_fen("k7/2p5/5p2/3N4/1P6/4P3/8/K7 w - - 0 1");

    let (b, a) = state.get_legal_move_board(35, PType::Knight, true);

    display_bit_board(b);
    display_bit_board(a);
}

// launches the perft to check for differences to the true one (also checks for zobrist hashing
// mistakes)
fn launch_perft() {
    fn perft(depth: u32, mut state: State) -> u32 {
        if depth == 0 {
            return 1;
        }

        let mut total_moves = 0;

        let moves = state.get_moves();

        for m in moves {
            let next = state.post_move(m);
            let expected = next.calculate_initial_hash();
            if next.hash != expected {
                panic!(
                    "Hash mismatch after move {} (diff={:#018x})",
                    move_to_uci(m),
                    next.hash ^ expected
                );
            }
            total_moves += perft(depth - 1, next);
        }

        total_moves
    }

    let mut state =
        State::from_fen("r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1");
    state.hash = state.calculate_initial_hash();

    for depth in 1..10 {
        let num_leaf = perft(depth, state);

        println!("Depth: {depth}\nLeaves: {num_leaf}");
    }
}

fn start_uci() {
    let stdin = io::stdin();
    let mut state = State::default();
    let tt = Arc::new(Mutex::new(TT::new(1024)));
    let mut is_self_white = true;
    let mut num_moves = 0;
    let mut tree_search = false;
    let mut default_startposition = true;

    // shared atomic flag for the thread that runs the search
    let stop_search = Arc::new(AtomicBool::new(false));

    for line in stdin.lock().lines() {
        let line = line.unwrap();
        let message = parse_one(&line);

        match message {
            UciMessage::Uci => {
                let mut args = args();
                args.next();
                if let Some(version) = args.next() {
                    println!("id name Chengine-v{}", version);
                    println!("id author Wlegby");
                    println!("uciok");
                } else {
                    println!("id name Chengine-vUNKNOWN");
                    println!("id author Wlegby");
                    println!("uciok");
                }
            }
            UciMessage::IsReady => {
                println!("readyok");
            }
            UciMessage::UciNewGame => {
                // resets the board to the standard starting position
                state = State::default();
                num_moves = 0;
                tree_search = false;
                default_startposition = true;
            }
            UciMessage::Position {
                startpos,
                fen,
                moves: uci_moves,
            } => {
                // updates the internal board
                // and loads the custom fen if it's given, elese default position
                if let Some(custom_fen) = fen {
                    default_startposition = false;
                    state = State::from_fen(&custom_fen.to_string());
                } else if startpos {
                    state = State::default();
                }

                state.hash = state.calculate_initial_hash();
                state.pos_history[state.history_idx] = state.hash;

                for m in uci_moves {
                    let mut move_string = m.to_string();

                    let _move = uci_to_move(&move_string);
                    state.make_move(_move);
                    num_moves += 1;
                }

                is_self_white = state.white_to_move;
            }
            UciMessage::Go {
                time_control,
                search_control,
            } => {
                let mut depth_given = false;

                let set_depth = if let Some(sc) = search_control {
                    if let Some(d) = sc.depth {
                        depth_given = true;
                        d as u32
                    } else {
                        0
                    }
                } else {
                    0
                };

                if num_moves == 0 && !tree_search && default_startposition {
                    let mut rng = rand::rng();
                    let m = *[
                        "g1f3", "c2c4", "g2g3", "b2b3", "f2f4", "b1c3", "b2b4", "e2e3", "a2a3",
                        "d2d3", "e2e4", "d2d4",
                    ]
                    .choose(&mut rng)
                    .unwrap_or(&"e2e4");

                    println!("bestmove {m}");
                } else if num_moves <= 15 && !tree_search && !depth_given {
                    if let Some(m) = lookup_move(state.hash) {
                        println!("info depth 0 score 0 pv {}", move_to_uci(m));
                        println!("bestmove {}", move_to_uci(m));
                    } else {
                        tree_search = true;
                    }
                } else {
                    tree_search = true;
                }

                if tree_search {
                    let mut state_clone = state.clone();
                    let stop_search_clone = Arc::clone(&stop_search);
                    // resets the stop flag before starting the search
                    stop_search_clone.store(false, Ordering::Relaxed);
                    let tt_clone = Arc::clone(&tt);
                    let mut max_depth = if state.endgame > 0.75 { 8 } else { 7 };

                    let target_time =
                        calculate_move_time(&time_control, state.white_to_move, state.endgame);

                    // spawns a new thread for the search so that the UCI command receiver is still
                    // active
                    thread::spawn(move || {
                        let mut rng = rand::rng();
                        let mut moves = state_clone.get_moves();

                        let mut locked_tt = tt_clone.lock().unwrap();

                        let idx = locked_tt.get_index(state.hash);
                        let tt_entry = if !locked_tt.is_empty(idx) {
                            let entry = locked_tt.get_entry(idx);
                            if entry.hash == state.hash {
                                Some(locked_tt.get_entry(idx).best_move)
                            } else {
                                None
                            }
                        } else {
                            None
                        };

                        println!(
                            "going depth {} (endgame: {})",
                            if depth_given { set_depth } else { max_depth },
                            state.endgame
                        );
                        moves.sort_unstable_by_key(|&m| {
                            std::cmp::Reverse(score_move(&state, m, None))
                        });

                        let mut best_move = None;
                        let mut final_eval = 0;

                        let mut depth = 0;
                        let time_start = Instant::now();
                        let deadline = time_start + target_time;
                        let mut nodes = 0;

                        while (depth < max_depth && depth < 64 && !depth_given)
                            || (depth_given && depth <= set_depth)
                        {
                            let next_move = search(
                                state,
                                depth,
                                -i32::MAX,
                                i32::MAX,
                                &stop_search_clone,
                                &mut locked_tt,
                                &mut nodes,
                                true,
                                deadline,
                                0,
                            );

                            // if stop is given, discard the incomplete depth
                            if stop_search_clone.load(Ordering::Relaxed) {
                                break;
                            }

                            // save the best move
                            if let (Some(m), eval) = next_move {
                                best_move = Some(m);
                                final_eval = eval;

                                // print the debug info
                                let score_string = format_uci_score(final_eval);
                                let move_str = move_to_uci(m);
                                let dt = Instant::now() - time_start;

                                println!(
                                    "info depth {} score {} time {} nodes {} pv {}",
                                    depth,
                                    score_string,
                                    dt.as_millis(),
                                    nodes,
                                    move_str
                                );

                                if final_eval >= 900_000 {
                                    break;
                                }
                            }

                            if depth == max_depth - 1 && !depth_given {
                                let dt = time_start.elapsed();
                                // extend max_depth if it didn't take long enough
                                if dt < target_time {
                                    max_depth += 1;
                                }
                            }

                            depth += 1;
                        }

                        //prints best move after full depth search
                        if let Some(m) = best_move {
                            println!("bestmove {}", move_to_uci(m));
                        } else if let Some(&fallback_move) = moves.choose(&mut rng) {
                            println!("bestmove {}", move_to_uci(fallback_move));
                        }
                    });
                }
            }
            // stops the search
            UciMessage::Stop => {
                stop_search.store(true, Ordering::Relaxed);
            }
            UciMessage::Quit => {
                // idk stops search if quitting so that no thread is just runing around loosely
                stop_search.store(true, Ordering::Relaxed);
                return;
            }
            _ => {}
        }
    }
}

fn calculate_move_time(
    time_control: &Option<UciTimeControl>,
    is_white: bool,
    endgame: f32,
) -> Duration {
    const FALLBACK_TIME: Duration = Duration::from_millis(1800);
    const MOVE_OVERHEAD_MS: u64 = 50; // buffer for UCI/thread latency

    match time_control {
        Some(UciTimeControl::TimeLeft {
            white_time,
            black_time,
            white_increment,
            black_increment,
            moves_to_go,
        }) => {
            let remaining = if is_white { *white_time } else { *black_time };
            let increment = if is_white {
                *white_increment
            } else {
                *black_increment
            };

            let Some(rem) = remaining else {
                return FALLBACK_TIME;
            };

            let rem_ms = rem.num_milliseconds().max(0) as u64;
            let inc_ms = increment
                .map(|i| i.num_milliseconds().max(0) as u64)
                .unwrap_or(0);

            // just making sure not to use the last few ms so that in case of slow internet it
            // doesn't loose
            let usable_ms = rem_ms.saturating_sub(MOVE_OVERHEAD_MS);

            let (allocated_ms, safe_cap_ms) = match moves_to_go {
                Some(mtg) => {
                    // gets the mtg from the uci
                    let mtg = (*mtg as u64).max(1);
                    let alloc = (usable_ms / mtg) + (inc_ms * 3 / 4);
                    let cap = (usable_ms * 80) / 100;
                    (alloc, cap)
                }
                None => {
                    // estimate the moves to go
                    let phase = endgame.clamp(0.0, 1.0);
                    let est_moves = (35.0 - 15.0 * phase) as u64;
                    let alloc = (usable_ms / est_moves) + (inc_ms * 3 / 4);
                    // rather give little time
                    let cap = (usable_ms / 4).max(inc_ms);
                    (alloc, cap)
                }
            };

            let max_time = if endgame > 0.6 {
                Duration::from_secs(10)
            } else {
                Duration::from_secs(5)
            };

            Duration::from_millis(allocated_ms.min(safe_cap_ms).min(usable_ms).max(10))
                .min(max_time)
        }
        Some(UciTimeControl::MoveTime(mt)) => {
            let ms = mt.num_milliseconds().max(0) as u64;
            Duration::from_millis(ms.saturating_sub(MOVE_OVERHEAD_MS).max(10))
        }
        Some(UciTimeControl::Infinite) => Duration::from_secs(10),
        _ => FALLBACK_TIME,
    }
}
