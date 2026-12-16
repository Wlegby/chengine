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
use vampirc_uci::{parse_one, UciMessage};

use crate::tt::TT;

include!(concat!(env!("OUT_DIR"), "/tables.rs"));

fn main() {
    start_uci();
    // debug();
    // launch_perft();
}

fn debug() {
    let mut state = State::from_fen("k7/2p5/5p2/3N4/1P6/4P3/8/K7 w - - 0 1");

    let (b, a) = state.get_legal_move_board(35, PType::Knight, true);

    display_bit_board(b);
    display_bit_board(a);
}

fn launch_perft() {
    fn perft(depth: u32, mut state: State) -> u32 {
        if depth == 0 {
            return 1;
        }

        let mut total_moves = 0;

        let moves = state.get_moves();

        for m in moves {
            total_moves += perft(depth - 1, state.post_move(m));
        }

        total_moves
    }

    let mut state = State::default();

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

    // Create a shared atomic flag to signal when to stop searching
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
                // Reset the board to the standard starting position
                state = State::default();
            }
            UciMessage::Position {
                startpos,
                fen,
                moves: uci_moves,
            } => {
                // Update your internal board.
                // If the GUI sends a custom FEN, load it. Otherwise, load startpos.
                if let Some(custom_fen) = fen {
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
            UciMessage::Go { .. } => {
                if num_moves == 0 && !tree_search {
                    let mut rng = rand::rng();
                    let m = *[
                        "g1f3", "c2c4", "g2g3", "b2b3", "f2f4", "b1c3", "b2b4", "e2e3", "a2a3",
                        "d2d3", "e2e4", "d2d4",
                    ]
                    .choose(&mut rng)
                    .unwrap_or(&"e2e4");

                    println!("bestmove {m}");
                } else if num_moves <= 15 && !tree_search {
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

                    // Reset the stop flag
                    stop_search_clone.store(false, Ordering::Relaxed);

                    let tt_clone = Arc::clone(&tt);

                    let mut max_depth = if state.endgame > 0.75 { 8 } else { 7 };

                    // Spawn a new thread for the search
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

                        println!("going depth {max_depth} (endgame: {})", state.endgame);
                        moves.sort_unstable_by_key(|&m| {
                            std::cmp::Reverse(score_move(&state, m, None))
                        });

                        let mut best_move = None;
                        let mut final_eval = 0;

                        let mut depth = 0;
                        let time_start = Instant::now();
                        let mut nodes = 0;

                        while depth < max_depth {
                            let next_move = search(
                                state,
                                depth,
                                -i32::MAX,
                                i32::MAX,
                                &stop_search_clone,
                                &mut locked_tt,
                                &mut nodes,
                                true,
                            );

                            // If we were interrupted by a `stop` command, discard the
                            // incomplete results of this depth and break out.
                            if stop_search_clone.load(Ordering::Relaxed) {
                                break;
                            }

                            // Otherwise, record the completed depth's best move
                            if let (Some(m), eval) = next_move {
                                best_move = Some(m);
                                final_eval = eval;

                                if final_eval >= 900_000 {
                                    break;
                                }

                                // print the info
                                let score_string = format_uci_score(final_eval, depth);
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
                            }

                            if depth == max_depth - 1 {
                                let dt = Instant::now() - time_start;
                                // extend max_depth if it didn't take long enough
                                if dt < Duration::from_millis(1800) {
                                    max_depth += 1;
                                }
                            }

                            depth += 1;
                        }

                        // Print the best move found before being stopped (or after full depth)
                        if let Some(m) = best_move {
                            println!("bestmove {}", move_to_uci(m));
                        } else if let Some(&fallback_move) = moves.choose(&mut rng) {
                            println!("bestmove {}", move_to_uci(fallback_move));
                        }
                    });
                }
            }
            UciMessage::Stop => {
                // Tell the search thread to abort
                stop_search.store(true, Ordering::Relaxed);
            }
            UciMessage::Quit => {
                // Ensure we clean up search before exiting
                stop_search.store(true, Ordering::Relaxed);
                return;
            }
            _ => {}
        }
    }
}
