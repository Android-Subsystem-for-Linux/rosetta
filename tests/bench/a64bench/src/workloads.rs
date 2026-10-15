//! 编译器生成的普通算法输入；完整分配成本保留在混合 Map 项中。
use std::{collections::BTreeMap, hint::black_box, time::Instant};

fn input(size: usize) -> Vec<u64> {
    let mut state = 0x123456789abcdef0_u64;
    (0..size)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        })
        .collect()
}

#[inline(never)]
fn walk_tree(items: &[u64]) -> u64 {
    let mut tree = BTreeMap::new();
    for &key in items {
        tree.insert(key, key.rotate_left(17));
    }
    let mut sum = 0_u64;
    for &key in items {
        sum = sum.wrapping_add(*tree.get(&black_box(key)).unwrap());
    }
    for &key in items.iter().step_by(3) {
        tree.remove(&key);
    }
    for (&key, &value) in tree.range(..) {
        sum = sum.wrapping_add(key ^ value);
    }
    sum
}

#[inline(never)]
fn traverse(nodes: &[(u64, usize, usize)], index: usize) -> u64 {
    if index >= nodes.len() {
        return 0;
    }
    let (value, left, right) = nodes[index];
    value
        .wrapping_add(traverse(nodes, left))
        .wrapping_add(traverse(nodes, right))
}

#[inline(never)]
fn parse_text(bytes: &[u8]) -> u64 {
    let (mut cursor, mut sum) = (0_usize, 0_u64);
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'0'..=b'9' => {
                let mut number = 0_u64;
                while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                    number = number
                        .wrapping_mul(10)
                        .wrapping_add((bytes[cursor] - b'0') as u64);
                    cursor += 1;
                }
                sum = sum.wrapping_add(number);
            }
            b'"' => {
                cursor += 1;
                while cursor < bytes.len() && bytes[cursor] != b'"' {
                    if bytes[cursor] == b'\\' {
                        cursor += 1;
                    }
                    if cursor < bytes.len() {
                        sum = sum.wrapping_add(bytes[cursor] as u64);
                        cursor += 1;
                    }
                }
                cursor += usize::from(cursor < bytes.len());
            }
            _ => {
                cursor += 1;
            }
        }
    }
    sum
}

fn report(kernel: &str, pass: usize, start: Instant, checksum: u64) {
    println!(
        "{{\"kernel\":\"{kernel}\",\"pass\":{pass},\"ns\":{},\"checksum\":{checksum}}}",
        start.elapsed().as_nanos()
    );
}

pub fn run(passes: usize, only: &str) {
    assert!(matches!(
        only,
        "all" | "sort" | "ordered_map" | "recursive_tree" | "text_parser"
    ));
    let values = input(131072);
    let nodes: Vec<_> = values
        .iter()
        .enumerate()
        .map(|(i, &value)| (value, i * 2 + 1, i * 2 + 2))
        .collect();
    let text: String = values
        .iter()
        .take(16384)
        .enumerate()
        .map(|(i, value)| format!("{{\"key\":\"item_{i}\",\"value\":{value},\"flag\":true}}\n"))
        .collect();
    for pass in 1..=passes {
        if only == "all" || only == "sort" {
            let mut sorted = values.clone();
            let start = Instant::now();
            sorted.sort_unstable();
            let elapsed = start.elapsed().as_nanos();
            assert!(sorted.windows(2).all(|pair| pair[0] <= pair[1]));
            let sum = sorted.iter().enumerate().fold(0_u64, |sum, (i, v)| {
                sum.wrapping_add(v.rotate_left((i & 63) as u32))
            });
            println!("{{\"kernel\":\"sort\",\"pass\":{pass},\"ns\":{elapsed},\"checksum\":{sum}}}");
        }
        if only == "all" || only == "ordered_map" {
            let start = Instant::now();
            let sum = walk_tree(black_box(&values[..32768]));
            report("ordered_map", pass, start, sum);
        }
        if only == "all" || only == "recursive_tree" {
            let start = Instant::now();
            let mut sum = 0_u64;
            for _ in 0..40 {
                sum = sum.wrapping_add(traverse(black_box(&nodes), 0));
            }
            report("recursive_tree", pass, start, sum);
        }
        if only == "all" || only == "text_parser" {
            let start = Instant::now();
            let mut sum = 0_u64;
            for _ in 0..40 {
                sum = sum.wrapping_add(parse_text(black_box(text.as_bytes())));
            }
            report("text_parser", pass, start, sum);
        }
    }
}
