use rand::rngs::ThreadRng;
use rand::seq::IndexedRandom;
use rand::seq::IteratorRandom;
use rand::RngExt;

use crate::board::ColorBoards;
use crate::board::Move;
use crate::board::PType;
use crate::board::Piece;
use crate::board::State;
use crate::constants::BLACK_BISHOP;
use crate::constants::BLACK_KING;
use crate::constants::BLACK_KNIGHT;
use crate::constants::BLACK_PAWN;
use crate::constants::BLACK_QUEEN;
use crate::constants::BLACK_ROOK;
use crate::constants::PROMOTION_BISHOP;
use crate::constants::PROMOTION_KNIGHT;
use crate::constants::PROMOTION_QUEEN;
use crate::constants::PROMOTION_ROOK;
use crate::constants::WHITE_BISHOP;
use crate::constants::WHITE_KING;
use crate::constants::WHITE_KNIGHT;
use crate::constants::WHITE_PAWN;
use crate::constants::WHITE_QUEEN;
use crate::constants::WHITE_ROOK;
use crate::tt::TTEntry;
use crate::tt::TTFlag;
use crate::tt::TT;

use std::collections::HashMap;
use std::error::Error;
use std::fs;
use std::io;
use std::io::Write;
use std::ops::Index;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::_pext_u64;
use std::time::Instant;

#[repr(C, packed)]
struct BookEntry {
    position_hash: u64, // 8 bytes Zobrist hash
    num_moves: u8,
    best_moves: [u16; 20],
}

// the self-made opening book
static BOOK_DATA: &[u8] = include_bytes!("../books/opening_book_new.bin");

pub fn lookup_move(current_zobrist_hash: u64) -> Option<u16> {
    let entries = unsafe {
        std::slice::from_raw_parts(
            BOOK_DATA.as_ptr() as *const BookEntry,
            BOOK_DATA.len() / std::mem::size_of::<BookEntry>(),
        )
    };

    let mut rng = rand::rng();

    match entries.binary_search_by_key(&current_zobrist_hash, |e| e.position_hash) {
        Ok(index) => {
            let range = entries[index].num_moves;
            if range <= 2 {
                return None;
            }
            let mut choice = rng.random_range(0..range);
            let m = entries[index].best_moves[choice as usize];
            if m == 0 {
                return None;
            }
            Some(m)
        }
        Err(_) => None,
    }
}

// give a score to reward pushing the king to the corner in endgames
pub fn king_to_corner_endgame(king_square: usize, other_king_square: usize, endgame: f32) -> i32 {
    let (self_x, self_y) = (king_square as i32 % 8, king_square as i32 / 8);
    let (other_x, other_y) = (other_king_square as i32 % 8, other_king_square as i32 / 8);

    // more important to bring to edge
    let dst_center_x = (3 - other_x).max(other_x - 4);
    let dst_center_y = (3 - other_y).max(other_y - 4);
    let tot_dist = dst_center_x + dst_center_y;

    // less important to bring together
    let tot_dist_kings = (self_x - other_x).abs() + (self_y - other_y).abs();

    let eval = tot_dist * 10 + (14 - tot_dist_kings) * 4;
    (eval as f32 * endgame * 2.0) as i32
}

// a quick scoring function for move ordering
pub fn score_move(state: &State, m: Move, tt_move: Option<Move>) -> i32 {
    if Some(m) == tt_move {
        return 100_000_000;
    }

    let from = (m & 0b111111) as usize;
    let to = ((m & (0b111111 << 6)) >> 6) as usize;
    let prom = m & (0b1111 << 12);

    let mut score = 0;

    // improve castling
    if let Some(k) = state.pieces_list[from] {
        if k._type == PType::King && from.abs_diff(to) == 2 {
            score += 9000;
        }
    }

    // improve queen promotion
    if prom == PROMOTION_QUEEN {
        score += 9000;
    } else if prom != 0 {
        score += 1000;
    }

    let position_buf = match state.pieces_list[from] {
        Some(p) => {
            let table = match (p.white, p._type) {
                (true, PType::Pawn) => &WHITE_PAWN,
                (true, PType::Knight) => &WHITE_KNIGHT,
                (true, PType::Bishop) => &WHITE_BISHOP,
                (true, PType::Rook) => &WHITE_ROOK,
                (true, PType::Queen) => &WHITE_QUEEN,
                (true, PType::King) => &WHITE_KING,
                (false, PType::Pawn) => &BLACK_PAWN,
                (false, PType::Knight) => &BLACK_KNIGHT,
                (false, PType::Bishop) => &BLACK_BISHOP,
                (false, PType::Rook) => &BLACK_ROOK,
                (false, PType::Queen) => &BLACK_QUEEN,
                (false, PType::King) => &BLACK_KING,
            };
            table[to] - table[from]
        }
        None => 0,
    };

    score += position_buf;

    // improve capturing good pieces with bad pieces
    if let Some(victim) = state.pieces_list[to] {
        if let Some(attacker) = state.pieces_list[from] {
            // Give a high base score for capturing, then add victim value and subtract attacker value
            score += 10000 + victim.score() - attacker.score();
        }
    }

    score
}

// the main recursive search function
pub fn search(
    mut state: State,
    depth: u32,
    mut alpha: i32,
    mut beta: i32,
    stop_flag: &AtomicBool,
    tt: &mut TT,
    nodes: &mut u64,
    is_root: bool,
    deadline: Instant,
    ply: u32,
) -> (Option<Move>, i32) {
    *nodes += 1;

    if (*nodes & 2047) == 0 && Instant::now() >= deadline {
        stop_flag.store(true, Ordering::Relaxed);
    }

    if stop_flag.load(Ordering::Relaxed) {
        return (None, state.evaluate());
    }

    if !is_root && (state.half_move_clock >= 99 || state.is_repetition() || state.is_draw()) {
        return (None, 0);
    }

    let tt_index = tt.get_index(state.hash);
    let mut tt_move = None;

    if !tt.is_empty(tt_index) {
        let entry = tt.get_entry(tt_index);
        if entry.hash == state.hash {
            tt_move = Some(entry.best_move);
            if !is_root && entry.depth >= depth {
                match entry.flag {
                    TTFlag::Exact => return (Some(entry.best_move), entry.score),
                    TTFlag::Alpha if entry.score <= alpha => {
                        return (Some(entry.best_move), entry.score)
                    }
                    TTFlag::Beta if entry.score >= beta => {
                        return (Some(entry.best_move), entry.score)
                    }
                    _ => {}
                }
            }
        }
    }

    if depth == 0 {
        return (None, state.evaluate());
    }

    let moves = state.get_moves();
    let mut scored_moves: Vec<(Move, i32)> = moves
        .into_iter()
        .map(|m| (m, score_move(&state, m, tt_move)))
        .collect();

    let (board, other) = if state.white_to_move {
        (state.white, state.black)
    } else {
        (state.black, state.white)
    };

    if scored_moves.is_empty() {
        // inside search(), when checkmated:
        const MATE_SCORE: i32 = 2_000_000_000;
        let score = if board.king & other.attacks != 0 {
            -(MATE_SCORE - ply as i32)
        } else {
            0
        };
        return (None, score);
    }

    let mut best_move = None;
    let mut best_moves: Vec<Move> = Vec::new();
    let mut max_eval = -i32::MAX;
    let old_alpha = alpha;

    for i in 0..scored_moves.len() {
        if stop_flag.load(Ordering::Relaxed) {
            break;
        }

        let mut best_idx = i;
        let mut best_score = scored_moves[i].1;
        for j in (i + 1)..scored_moves.len() {
            if scored_moves[j].1 > best_score {
                best_score = scored_moves[j].1;
                best_idx = j;
            }
        }
        scored_moves.swap(i, best_idx);
        let m = scored_moves[i].0;

        let mut new_state = state.clone();
        new_state.make_move(m);

        let is_quiet = state.pieces_list[(m as usize & 0b111111_000000) >> 6].is_none()
            && (m as usize & 0b1111_000000_000000) == 0;

        let mut opponent_eval;
        if i >= 4
            && depth >= 3
            && is_quiet
            && board.attacks & other.king == 0
            && board.king & other.attacks == 0
        {
            opponent_eval = search(
                new_state,
                depth - 2,
                -beta,
                -alpha,
                stop_flag,
                tt,
                nodes,
                false,
                deadline,
                ply + 1,
            )
            .1;

            if -opponent_eval > alpha {
                opponent_eval = search(
                    new_state,
                    depth - 1,
                    -beta,
                    -alpha,
                    stop_flag,
                    tt,
                    nodes,
                    false,
                    deadline,
                    ply + 1,
                )
                .1;
            }
        } else {
            opponent_eval = search(
                new_state,
                depth - 1,
                -beta,
                -alpha,
                stop_flag,
                tt,
                nodes,
                false,
                deadline,
                ply + 1,
            )
            .1;
        }

        let our_eval = -opponent_eval;

        if stop_flag.load(Ordering::Relaxed) {
            break;
        }

        if our_eval > max_eval {
            max_eval = our_eval;
            best_move = Some(m);
            if is_root && depth == 1 {
                best_moves.clear();
                best_moves.push(m);
            }
        } else if our_eval == max_eval && is_root && depth == 1 {
            best_moves.push(m);
        }

        alpha = alpha.max(our_eval);

        if alpha >= beta {
            break;
        }
    }

    if is_root && depth == 1 && !best_moves.is_empty() {
        let mut rng = rand::rng();
        if let Some(&random_best) = best_moves.choose(&mut rng) {
            best_move = Some(random_best);
        }
    }

    if !stop_flag.load(Ordering::Relaxed) && max_eval.abs() < 900_000 {
        if let Some(m) = best_move {
            let flag = if max_eval >= beta {
                TTFlag::Beta
            } else if max_eval > old_alpha {
                TTFlag::Exact
            } else {
                TTFlag::Alpha
            };

            tt.add_entry(TTEntry {
                hash: state.hash,
                depth,
                score: max_eval,
                best_move: m,
                flag,
            });
        }
    }

    (best_move, max_eval)
}

// converts a uci move to a u16 move
pub fn uci_to_move(uci: &str) -> Move {
    let col_from = match uci.chars().nth(0).expect("Expected valid uci") {
        'a' => 0,
        'b' => 1,
        'c' => 2,
        'd' => 3,
        'e' => 4,
        'f' => 5,
        'g' => 6,
        'h' => 7,
        _ => {
            println!("{uci}");
            panic!("Expected valid uci");
        }
    };

    let row_from = uci
        .chars()
        .nth(1)
        .expect("Expected valid uci")
        .to_string()
        .parse::<u16>()
        .expect("Expected valid uci")
        - 1;

    let col_to = match uci.chars().nth(2).expect("Expected valid uci") {
        'a' => 0,
        'b' => 1,
        'c' => 2,
        'd' => 3,
        'e' => 4,
        'f' => 5,
        'g' => 6,
        'h' => 7,
        _ => panic!("Expected valid uci"),
    };

    let row_to = uci
        .chars()
        .nth(3)
        .expect("Expected valid uci")
        .to_string()
        .parse::<u16>()
        .expect("Expected valid uci")
        - 1;

    let promotion = if let Some(c) = uci.chars().nth(4) {
        match c {
            'q' => PROMOTION_QUEEN,
            'r' => PROMOTION_ROOK,
            'b' => PROMOTION_BISHOP,
            'n' => PROMOTION_KNIGHT,
            _ => {
                println!("{uci}");
                panic!("Expected valid uci")
            }
        }
    } else {
        0
    };

    let from = col_from + row_from * 8;
    let to = (col_to + row_to * 8) << 6;

    promotion | to | from
}

// converts u16 moves to UCI
pub fn move_to_uci(_move: Move) -> String {
    let (prom, to, from) = (
        _move & (0b1111 << 12),
        (_move & (0b111111 << 6)) >> 6,
        _move & 0b111111,
    );

    fn idx_to_uci(idx: u16) -> String {
        let r = idx / 8;
        let c = idx % 8;

        let col = match c {
            0 => "a",
            1 => "b",
            2 => "c",
            3 => "d",
            4 => "e",
            5 => "f",
            6 => "g",
            7 => "h",
            _ => panic!("Expected the index to be in range"),
        };

        format!("{}{}", col, (r + 1).to_string())
    }

    let promotion = match prom {
        PROMOTION_QUEEN => "q",
        PROMOTION_BISHOP => "b",
        PROMOTION_KNIGHT => "n",
        PROMOTION_ROOK => "r",
        _ => "",
    };

    format!("{}{}{}", idx_to_uci(from), idx_to_uci(to), promotion)
}

// chooses either the builtin BMI2 pext or the code pext depending on if the hardwares had BMI2
pub fn pext(blockers: u64, moves: u64) -> u64 {
    if is_x86_feature_detected!("bmi2") {
        unsafe {
            return _pext_u64(blockers, moves);
        }
    } else {
        let mut hash = 0;

        let mut c = 0;
        for i in 0..64 {
            if (moves >> i) & 1 == 1 {
                hash |= ((blockers >> i) & 1) << c;
                c += 1;
            }
        }

        hash
    }
}

// removes the last square of it's slide by removing all borders (except when the starting square is
// on a border itself)
pub const fn remove_border_rook(board: u64, idx: u8) -> u64 {
    let a: u64 = 0x0101010101010101;
    let h: u64 = a << 7;
    let c1: u64 = 0xFF;
    let c8: u64 = c1 << (8 * 7);

    let p: u64 = 1 << idx;
    let mut num = 0;

    if p & c1 != 0 {
        num += 1;
    }
    if p & a != 0 {
        num += 2;
    }
    if p & c8 != 0 {
        num += 4;
    }
    if p & h != 0 {
        num += 7;
    }

    board
        & !match num {
            1 => a | h | c8,
            2 => h | c1 | c8,
            3 => h | c8,
            4 => a | h | c1,
            6 => h | c1,
            7 => a | c1 | c8,
            8 => a | c8,
            11 => a | c1,
            _ => a | h | c1 | c8,
        }
}

pub const fn remove_border(board: u64) -> u64 {
    let a: u64 = 0x0101010101010101;
    let h: u64 = a << 7;
    let c1: u64 = 0xFF;
    let c8: u64 = c1 << 8 * 7;

    let border = a | h | c1 | c8;

    board & !border
}

// translates fen position notation to square indices
pub fn fen_pos_notation_to_sq_index(pos: &str) -> u64 {
    if pos.len() != 2 {
        panic!("Invalid position");
    }

    let mut chars = pos.chars();

    let column = chars.next().unwrap();
    let row: u8 = chars.next().unwrap().to_string().parse().unwrap();

    let col = match column {
        'a' => 0,
        'b' => 1,
        'c' => 2,
        'd' => 3,
        'e' => 4,
        'f' => 5,
        'g' => 6,
        'h' => 7,
        _ => panic!("Invalid position"),
    };

    (col + row * 8) as u64 // the idx
}

// translates fen positions to bitboards
pub fn fen_positions_to_bitboards(
    fen: &str,
    pieces: &mut [Option<Piece>; 64],
    castling: &str,
) -> (ColorBoards, ColorBoards) {
    let mut white = ColorBoards::default();
    let mut black = ColorBoards::default();

    let rows: Vec<&str> = fen.split('/').rev().collect();

    let mut idx = 0;
    for row in rows {
        for c in row.chars() {
            if c.is_alphabetic() {
                let boards = if c.is_uppercase() {
                    &mut white
                } else {
                    &mut black
                };

                match c.to_ascii_lowercase() {
                    'p' => {
                        boards.pawn |= 1 << idx;
                        pieces[idx] = Some(Piece {
                            white: c.is_uppercase(),
                            _type: PType::Pawn,
                        });
                    }
                    'r' => {
                        boards.rook |= 1 << idx;
                        pieces[idx] = Some(Piece {
                            white: c.is_uppercase(),
                            _type: PType::Rook,
                        });
                    }
                    'n' => {
                        boards.knight |= 1 << idx;
                        pieces[idx] = Some(Piece {
                            white: c.is_uppercase(),
                            _type: PType::Knight,
                        });
                    }
                    'b' => {
                        boards.bishop |= 1 << idx;
                        pieces[idx] = Some(Piece {
                            white: c.is_uppercase(),
                            _type: PType::Bishop,
                        });
                    }
                    'k' => {
                        boards.king |= 1 << idx;
                    }
                    'q' => {
                        boards.queen |= 1 << idx;
                        pieces[idx] = Some(Piece {
                            white: c.is_uppercase(),
                            _type: PType::Queen,
                        });
                    }
                    _ => panic!("Invalid piece type"),
                }

                idx += 1;
            } else {
                idx += c.to_string().parse::<usize>().expect("expected number");
            }
        }
    }

    for c in castling.chars() {
        let board = if c.is_uppercase() {
            &mut white
        } else {
            &mut black
        };

        if c.to_ascii_lowercase() == 'k' {
            board.castle_k = true
        } else if c.to_ascii_lowercase() == 'q' {
            board.castle_q = true
        }
    }

    white.update_all();
    black.update_all();

    (white, black)
}

pub fn format_uci_score(score: i32) -> String {
    const MATE_SCORE: i32 = 2_000_000_000;
    const MATE_THRESHOLD: i32 = 1_900_000_000;

    if score > MATE_THRESHOLD {
        let plies = MATE_SCORE - score;
        format!("mate {}", (plies + 1) / 2)
    } else if score < -MATE_THRESHOLD {
        let plies = MATE_SCORE + score;
        format!("mate -{}", (plies + 1) / 2)
    } else {
        format!("cp {}", score)
    }
}
