use std::sync::OnceLock;

const MODEL: &[u8] = include_bytes!("../../../assets/english-lts.bin");

pub(super) fn pronunciation(word: &str) -> String {
    static OUTPUTS: OnceLock<Vec<&str>> = OnceLock::new();
    let outputs = OUTPUTS.get_or_init(|| {
        include_str!("../../../assets/english-lts-phones.txt")
            .lines()
            .collect()
    });
    let mut context = Vec::with_capacity(word.len() + 8);
    context.extend_from_slice(b"000#");
    context.extend(word.bytes().filter(u8::is_ascii_lowercase));
    context.extend_from_slice(b"#000");
    let mut phones = Vec::new();
    let (roots, nodes) = MODEL.split_at(26 * 2);
    for position in 4..context.len() - 4 {
        let root = 2 * usize::from(context[position] - b'a');
        let mut node = u16::from_le_bytes([roots[root], roots[root + 1]]);
        loop {
            let rule = &nodes[6 * usize::from(node)..][..6];
            if rule[0] == 255 {
                let output = outputs[usize::from(rule[1])];
                if !output.is_empty() {
                    phones.push(output);
                }
                break;
            }
            let feature = usize::from(rule[0]);
            let neighbor = position - 4 + feature + usize::from(feature >= 4);
            let branch = if context[neighbor] == rule[1] { 2 } else { 4 };
            node = u16::from_le_bytes([rule[branch], rule[branch + 1]]);
        }
    }
    phones.join(" ")
}
