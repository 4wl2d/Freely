"""Tokenize references and hypotheses for speech measurement."""
import re
from collections import Counter
from unicodedata import normalize

TECHNICAL_TERMS = ['XML', 'API', 'Java', 'database', 'interface', 'specification', 'prototype', 'annotation']
AMI_WORD_PROFILE = "ami"
UNICODE_WORD_PROFILE = "unicode"
WORD_NORMALIZATIONS = {
    AMI_WORD_PROFILE: "Lowercase; ASCII alphanumeric words; internal apostrophes retained; punctuation/hyphens split; fillers/repetitions retained. No numeric expansion.",
    UNICODE_WORD_PROFILE: (
        "Lowercase NFC with Unicode alphanumeric words. Straight and curly internal apostrophes "
        "are equivalent. Other punctuation and hyphens split words. Fillers and repetitions "
        "are retained. е and ё are distinct. Numbers are scored as written."
    ),
}
AMI_WORD = re.compile(r"[A-Za-z0-9]+(?:'[A-Za-z0-9]+)?")
UNICODE_WORD = re.compile(r"[^\W_]+(?:'[^\W_]+)?")

def _word_tokens(text, word_profile):
    if word_profile == AMI_WORD_PROFILE:
        return AMI_WORD.findall(text)
    if word_profile == UNICODE_WORD_PROFILE:
        return UNICODE_WORD.findall(normalize("NFC", text).replace("’", "'"))
    raise ValueError(f"Unknown word profile {word_profile!r}")

def words(text, *, word_profile=AMI_WORD_PROFILE):
    return _word_tokens(text.lower(), word_profile)

def annotation_acronyms(text):
    text=re.sub(r'\b(?:[A-Za-z]_){2,}[A-Za-z]?',lambda m:m.group().replace('_',''),text)
    return re.sub(r'\b[A-Za-z]\.(?:\s*[A-Za-z]\.)+',lambda m:re.sub(r'[.\s]','',m.group()),text)

def technical_tokens(text, *, word_profile=AMI_WORD_PROFILE):
    return _word_tokens(annotation_acronyms(text), word_profile)

def technical_term_counts(reference, hypothesis, *, word_profile=AMI_WORD_PROFILE):
    """Count matches within one scoring unit, preserving case and repeated terms."""
    def counts(text):
        return Counter(token for token in technical_tokens(text, word_profile=word_profile)
                       if token in TECHNICAL_TERMS)

    expected = counts(reference)
    predicted = counts(hypothesis)
    return sum(expected.values()), sum(predicted.values()), sum((expected & predicted).values())


def question_tokens(text, *, word_profile=AMI_WORD_PROFILE):
    text=annotation_acronyms(text).lower()
    text=re.sub(r'\bon[- ]line\b','online',text)
    text=re.sub(r'\boff[- ]line\b','offline',text)
    return _word_tokens(text, word_profile)

def recognizes_tail(text, reference, *, word_profile=AMI_WORD_PROFILE):
    actual = question_tokens(text, word_profile=word_profile)
    expected = question_tokens(reference, word_profile=word_profile)[-2:]
    return bool(expected) and any(actual[i:i+len(expected)]==expected for i in range(len(actual)-len(expected)+1))
