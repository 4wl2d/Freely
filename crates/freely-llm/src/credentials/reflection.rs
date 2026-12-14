use crate::LlmEvent;

/// Hold only a possible credential prefix between visible text deltas. Provider
/// metadata may arrive between fragments, so only a terminal event releases it.
pub(crate) struct CredentialFilter<'a> {
    key: &'a [u8],
    prefix: Vec<usize>,
    pending: String,
}

impl Drop for CredentialFilter<'_> {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.pending.zeroize();
    }
}

#[derive(Debug)]
pub(crate) struct ReflectedCredential;

impl<'a> CredentialFilter<'a> {
    pub(crate) fn new(key: &'a str) -> Self {
        let key = key.as_bytes();
        let mut prefix = vec![0; key.len()];
        for index in 1..key.len() {
            prefix[index] = Self::advance(key, &prefix, prefix[index - 1], key[index]);
        }
        Self {
            key,
            prefix,
            pending: String::new(),
        }
    }

    fn advance(key: &[u8], prefix: &[usize], mut matched: usize, byte: u8) -> usize {
        while matched > 0 && key[matched] != byte {
            matched = prefix[matched - 1];
        }
        matched + usize::from(key[matched] == byte)
    }

    pub(crate) fn filter(
        &mut self,
        mut events: Vec<LlmEvent>,
    ) -> Result<Vec<LlmEvent>, ReflectedCredential> {
        if self.key.is_empty() {
            return Ok(events);
        }
        for event in &mut events {
            let LlmEvent::TextDelta(text) = event else {
                continue;
            };
            let mut matched = self.pending.len();
            for byte in text.bytes() {
                matched = Self::advance(self.key, &self.prefix, matched, byte);
                if matched == self.key.len() {
                    return Err(ReflectedCredential);
                }
            }
            if !self.pending.is_empty() {
                self.pending.push_str(text);
                *text = std::mem::take(&mut self.pending);
            }
            // A matching suffix begins with the key's first UTF-8 byte.
            if matched > 0 {
                self.pending = text.split_off(text.len() - matched);
            }
        }
        events.retain(|event| !matches!(event, LlmEvent::TextDelta(text) if text.is_empty()));
        if !self.pending.is_empty()
            && matches!(
                events.last(),
                Some(LlmEvent::Completed | LlmEvent::Incomplete(_))
            )
        {
            events.insert(
                events.len() - 1,
                LlmEvent::TextDelta(std::mem::take(&mut self.pending)),
            );
        }
        Ok(events)
    }
}

#[test]
fn ordinary_prefixes_survive_overlap_metadata_and_completion() {
    let mut filter = CredentialFilter::new("ёжёж-key");
    let text = |value: &str| LlmEvent::TextDelta(value.into());
    let usage = LlmEvent::Usage(Default::default());
    assert_eq!(
        filter.filter(vec![text("one ёжёж")]).unwrap(),
        [text("one ")]
    );
    assert_eq!(filter.filter(vec![usage.clone()]).unwrap(), [usage]);
    assert_eq!(filter.filter(vec![text("ёж")]).unwrap(), [text("ёж")]);
    assert_eq!(
        filter.filter(vec![LlmEvent::Completed]).unwrap(),
        [text("ёжёж"), LlmEvent::Completed]
    );
}
