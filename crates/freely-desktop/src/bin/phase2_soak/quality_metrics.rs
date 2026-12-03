// Match the AMI profile in Benchmarks/STT/text_metrics.py, including its single internal apostrophe.
pub(super) fn words(text: &str) -> Vec<String> {
    let text = text.to_lowercase();
    let bytes = text.as_bytes();
    let mut output = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_alphanumeric() {
            index += 1;
            continue;
        }
        let start = index;
        index += bytes[index..]
            .iter()
            .take_while(|byte| byte.is_ascii_alphanumeric())
            .count();
        if bytes.get(index) == Some(&b'\'')
            && bytes.get(index + 1).is_some_and(u8::is_ascii_alphanumeric)
        {
            index += 1;
            index += bytes[index..]
                .iter()
                .take_while(|byte| byte.is_ascii_alphanumeric())
                .count();
        }
        output.push(text[start..index].to_owned());
    }
    output
}

pub(super) fn edit_distance(reference: &[String], hypothesis: &[String]) -> usize {
    let mut previous: Vec<_> = (0..=hypothesis.len()).collect();
    let mut current = previous.clone();
    for (i, word) in reference.iter().enumerate() {
        current[0] = i + 1;
        for (j, observed) in hypothesis.iter().enumerate() {
            current[j + 1] = (current[j] + 1)
                .min(previous[j + 1] + 1)
                .min(previous[j] + usize::from(word != observed));
        }
        std::mem::swap(&mut current, &mut previous);
    }
    previous[hypothesis.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ami_word_segments_match_the_repository_profile() {
        assert_eq!(
            words("Rock'N'ROLL I'm well-known. John’s API v2  İ Éтест"),
            ["rock'n", "roll", "i'm", "well", "known", "john", "s", "api", "v2", "i"]
        );
    }

    #[test]
    fn edit_counts_include_silence_and_failed_decode() {
        assert_eq!(edit_distance(&words("a b c"), &words("a d e f")), 3);
        assert_eq!(edit_distance(&words("a b c"), &[]), 3);
        assert_eq!(edit_distance(&[], &words("a b")), 2);
    }
}
