//! A page's first row where the headline and the window's tools share it:
//! what this is, in words, at the left, and the tools at the right.
use super::fitted;

/// The least size, in rems, at which a headline still outranks the words of
/// the tools beside it. Below it the tools give up their words first.
const CALM: f32 = 1.25;

/// How a headline and the tools share the row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shared {
    /// The tools keep their words.
    pub words: bool,
    /// The headline's size, in rems.
    pub size: f32,
    /// Even the smallest headline has no room beside the tools: it opens the
    /// page under them, and the row holds only the tools.
    pub below: bool,
}

/// Shares a row `room` points wide between a headline, `natural` points wide
/// at `largest`, and the tools, which take `full` points with their words and
/// `icons` points without. The headline gives up its size before the tools
/// lose their words, and neither ever takes a second line. All widths are in
/// points on screen and all sizes in rems.
pub fn share_row(
    natural: f32,
    largest: f32,
    smallest: f32,
    room: f32,
    [full, icons]: [f32; 2],
) -> Shared {
    let calm = CALM.clamp(smallest, largest);
    for (words, tools, least) in [(true, full, calm), (false, icons, smallest)] {
        let left = room - tools;
        let (size, fits) = fitted(largest, least, natural, left);
        if fits && left > 0. {
            return Shared {
                words,
                size,
                below: false,
            };
        }
    }
    Shared {
        words: full <= room,
        size: largest,
        below: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // "Ready when you are" and "Where should speech become text?" at 100%
    // text, beside Privacy, Settings, Actions and Hide.
    const TOOLS: [f32; 2] = [200., 128.];

    #[test]
    fn a_headline_gives_up_its_size_before_the_tools_lose_their_words() {
        let short = share_row(250., 1.75, 1.125, 600., TOOLS);
        assert_eq!((short.words, short.size), (true, 1.75));
        let long = share_row(440., 1.75, 1.125, 600., TOOLS);
        assert!(long.words && long.size < 1.75 && long.size >= CALM);
        // In the smallest window the tools keep only their icons.
        let small = share_row(250., 1.75, 1.125, 320., TOOLS);
        assert!(!small.words && !small.below && small.size >= 1.125);
    }

    #[test]
    fn a_headline_without_room_opens_the_page_under_the_tools() {
        let shared = share_row(500., 1.75, 1.125, 320., TOOLS);
        assert!(shared.below && shared.words);
        assert_eq!(shared.size, 1.75);
        // At 200% text the tools alone fill the row.
        let doubled = share_row(500., 1.75, 1.125, 320., [400., 256.]);
        assert!(doubled.below && !doubled.words);
    }
}
