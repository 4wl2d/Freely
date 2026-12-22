# Freely design system

Freely sits beside a call. People glance at it while they talk, so it has to
read at a glance, stay calm while nothing needs them, and speak up clearly
when something does. This document describes the visual language and the
interaction rules that both desktop apps share. The code lives in
`crates/freely-desktop/src/ui`: `theme.rs` (tokens), `horizon.rs` (the
landscape), `backdrop.rs` (the material), `icons.rs` (icons), `kit.rs`
(controls), `page.rs` (the parts a page is made of), `answer_text.rs` (how an
answer is laid out), `prose.rs` (where a line may break), `model_list.rs` (a
long list of models), `text_room.rs` (how much of a field is left) and
`ending.rs` (what the end of a meeting says about it). Under
`page/`, `whole_lines.rs` and `text_lines.rs` end lists and text on whole
lines, `follow.rs` brings the control with the keyboard into sight, `sides.rs`
sets two lists beside each other, `beside.rs` keeps a speaker beside a turn,
`summary.rs` draws the rows of the start page and `header.rs` lets a headline
share its row with the window's tools. On Windows every page of the panel is a
`Screen` from `windows_app/view/page.rs`, which draws the header and the water
around it.

## Principles

1. **Calm until it matters.** Cool, quiet surfaces. Colour appears only
   where it carries meaning: mint for the call and the next step, sunrise
   for an answer, red for loss.
2. **One primary action per surface.** It names the outcome ("Start
   meeting", "Save and end"), not the mechanism ("OK", "Continue" where a
   better verb exists). Alternatives are secondary; tools are quiet.
3. **State is always visible, and never colour alone.** The header names
   the state in a word. Selected choices show a check or a radio dot.
   Switches move their knob or cross out their icon. Disabled controls stay
   in place and say why.
4. **Read above the water, act below it.** Every page has one waterline.
   What you read is above it; the controls that run the page float below it.
   Controls stay where they are: when space runs out they shorten their
   label or move into Actions, and never jump to another row.
5. **Every problem has a way out.** Errors appear as banners next to what
   failed, in the interface language, with the action that fixes them
   (Retry, Open System Settings, Use transcription only) and the raw detail
   only in diagnostics.
6. **Reading comes first.** Answers and the transcript lie directly on the
   sky, without a card, in the reading size. Chrome around them stays small.
   Never put a box inside a box.
7. **The system's settings win.** Reduce Motion, Increase Contrast, Reduce
   Transparency, Windows high-contrast themes and animation settings, text
   size from 100 to 200 percent, and both interface languages are part of
   every design, not variants added later.

## Identity: Luminous Daybreak

The brand art shows a mountain lake at sunrise with a waveform for a horizon.
The interface is that picture, and the picture says what the call is doing.

- **The waterline** crosses every page above its footer. In a meeting the two
  voices run along it, one bar for each second: Others rise above the water,
  you ripple below it, and the right edge is now. Nobody speaking is still
  water. A side that is muted has no bars. While a meeting ends, its last voices
  lie down as dots, once.
- **The sun belongs to AI answers.** It waits at the waterline when a meeting
  with AI answers can start, rises while an answer is written and stands while
  that answer is on screen. In Transcript, and in a meeting that only
  transcribes, there is no sun.
- **The sky** is cool mint at rest and turns violet, coral and apricot with
  the sun. When the meeting is paused the light leaves.
- **Mint** (`accent`) is you, the live call, the selected choice and the next
  step. **Sunrise** (`insight`) is everything the AI writes and the controls
  that ask for it. Nothing else is warm.

The picture never carries a state alone. The header names the state in words,
notices say what went wrong, and the landscape itself is hidden from screen
readers. High contrast removes the light and keeps the line, the bars and the
words.

The brand's own range of voices (`Horizon::welcome`) appears once, on
Welcome. The whole call (`horizon::call`) appears once, on the page that ends
it. The mark is five bars that stand while Freely listens and lie down as dots
while it does not (`kit::mark`). A problem has its icon in that place instead.

Icons are an original line set drawn on a 24-point grid with a 1.8-point
round stroke (`Icon` in `ui/icons.rs`). They take the colour of the text
around them and scale with the text size. `Icon::Hint`, the sun at the
waterline, marks everything the AI writes.

## Material

- On the Mac, AppKit draws the panel's glass behind GPUI: a full blur of the
  desktop, the canvas tint and the light of the landscape
  (`freely_platform_mac::panel::set_panel_glass`). GPUI's root has no fill.
- On Windows GPUI paints the whole root itself, in bands that never overlap
  (`horizon`). A page that draws a horizon leaves its root unfilled there too.
- GPUI adds the alpha of stacked layers instead of compositing it, so
  see-through layers never lie on each other. Three things may be
  see-through, and each lies directly on the page: a pane (`card_fill`), a
  field (`field_fill`) and the live turn (`live_fill`). Everything that can
  lie on one of them, such as controls, selections and chips, is opaque. So is
  a field in front of the waiting sun, whose light would turn it grey.
- Light comes from the water. Primary buttons are brighter at the foot.
  Selected things have a flat mint tint; they never look glossy.
- Settings is an opaque page without a landscape: it is for long reading.

## Tokens

### Colour roles

| Role | Use |
| --- | --- |
| `canvas` | The page. Drawn with the saved opacity. |
| `card` | Grouped content, sheets and popovers. |
| `control`, `control_hover` | Secondary and quiet controls. |
| `outline` | Quiet edges of controls and sheets. |
| `outline_strong` | Control boundaries that must be seen (3:1). |
| `ink`, `muted` | Primary and secondary text. |
| `accent` | Accent text and icons: links, selected labels, the live state. |
| `accent_fill`, `on_accent` | The primary action. |
| `accent_soft` | Selected rows and information banners. |
| `danger`, `danger_fill`, `on_danger`, `danger_soft` | Failures and confirmed destructive actions. |
| `warning`, `warning_soft` | Attention without failure. |
| `success`, `success_soft` | Confirmed outcomes. |
| `insight`, `insight_soft`, `insight_fill`, `on_insight` | AI answers and what asks for them. |
| `voice` | Others: their name in the transcript. |
| `focus` | The keyboard focus ring. |
| `selection` | Selected text. |

Every text role keeps at least 4.5:1 against every surface it can sit on,
including the sky, the water and the sunrise at 76, 85 and 100 percent opacity
over black, white, grey and orange desktops; 7:1 in the high-contrast palettes.
Focus rings and primary fills keep 3:1. The unit tests in `theme.rs` enforce
this, so a palette change that breaks contrast fails the build.

Increase Contrast and Reduce Transparency draw an opaque panel. A Windows
high-contrast theme replaces the palette with the four system colours
(`Palette::system`) and drops tints and shadows.

### Tones

`Tone` gives a meaning to a colour: `Neutral`, `Accent` (information, the
live state), `Success`, `Warning`, `Danger`, `Insight`. Banners, chips and
status lines take a tone and always add an icon or a word.

### Spacing, radii and type

- Spacing steps: 2, 4, 6, 8, 12, 16, 24 and 32 points (`theme::space`).
  The panel keeps its 16-point inset and 12-point gap, which native text
  fields on the Mac depend on. Containers (composer, sheets, buttons) start
  at the inset. Words on the open page start 4 points further in, at 20.
- Radii: 4 (keycaps), 10 (controls and rows), 14 (cards and banners), 16
  (sheets and the composer), 18 (the panel) (`theme::radius`). AI quick
  actions are the only pills.
- Type scale in rems, so the Mac text-size setting and the Windows text
  scale enlarge everything together (`theme::text`): display 2.25 (Welcome
  only), headline 1.75 (the one line a page says), title 1.25 (sheets and
  Settings pages), lead 1.125 (the first line of an answer), reading 1.0
  with a 1.5 line height, heading 0.9375, body 0.875, caption 0.75. Captions
  never carry essential information.
- Weights are semibold and regular. GPUI finds no medium face in the Mac's
  system font and draws regular instead, so `theme::weight` names the two that
  a short word can have: a name over other words, or a control. Windows draws
  both in medium.
- Apostrophes are straight, as in the transcript. GPUI breaks a line before a
  curly one, in the middle of a word.
- Words in sentences are drawn with `prose`, which never begins a line with a
  closing mark and never ends one with a Russian preposition or a number
  without its unit. A hint in the middle of a page breaks between its sentences
  first (`page::sentences`).
- A title that has to fit into one or two lines is cut with
  `page::text_lines::cut`. GPUI's own ellipsis can end in the middle of a
  Russian letter, which stops the app.
- The plate of a chosen or live line reaches 10 points past its words, on the
  open page (x 10) and inside a card alike.
- The water is `horizon::footer_height` deep (66 points at 100 percent), or
  `horizon::strip_height` in the compact strip. Words stay
  `horizon::clearance` above the line, where the voices are.

### Motion

Motion explains a change; it never decorates. Hover, press and sheets change at
once. The sun and the sky take 700 ms to rise once, when an answer starts, and
to settle when it is done; nothing moves in between, so a call costs no frames.
The voice trace steps once a second, and the page is drawn again only when
something on it changes. Under Reduce Motion (Mac) or with Windows animations
turned off, every change is immediate and spinners hold still.

## Components

All controls come from `ui/kit.rs`. The builders return GPUI elements, and
the caller adds the click handler and accessibility marker.

- **Button** (`kit::button`, `kit::icon_button`) with a role: `Primary`,
  `Secondary`, `Quiet`, `Destructive`, `DestructiveQuiet`, `Insight` (a quick
  ask), `InsightPrimary` (the one sunrise button when asking is the next
  step); a size: `Small` (26), `Regular` (30), `Large` (40); optional leading
  icon, trailing icon and shortcut keycap; `disabled` keeps the button
  visible, removes hover and leaves the tab order; `truncate` keeps a long
  label on one line; `hangs` lets a quiet button that comes first under a
  column of words start its word where theirs do. Icon-only buttons need a
  tooltip and an accessible name with the same words. A surface has at most one
  filled button, and never two sunrise ones.
- **States** (`kit::States`): `hovered`, `hovered_ink` and `focused`. GPUI
  replaces the whole text style of an element as soon as a state says anything
  about its text, so these carry the size and weight along. Never set a text
  colour in a bare `hover` or `focus`. A row of icon tools is `kit::tools`,
  which leaves room for their rings.
- **Field** (`kit::field`): the composer's container. It takes a mint edge
  while its text has focus.
- **Tab** (`kit::tab`): the views of a page, as words with an underline.
- **Choice row** (`kit::choice_row`) with a radio, check or disclosure mark,
  a title and an optional detail line. Selected rows are tinted and marked. The
  mark stands in the middle of the row. A row that shows more than its detail,
  such as the progress of a download, has the mark beside its name
  (`kit::tall_choice_row`).
- **Segmented control** (`kit::segmented`, `kit::segment`,
  `kit::segment_state` when an option can be unavailable) for two to four
  mutually exclusive views or values, such as Answer and Transcript or
  Markdown and Plain text.
- **Switch** (`kit::switch_track`) at the end of a row for settings that take
  effect immediately. What cannot be changed now fades with its mark
  (`kit::switch_track_off`, `kit::choice_mark_off`); a contrast theme draws it
  in GrayText instead. What a switch would send or cost stands under it as a
  plain note while it is off, and in amber once it is on (`kit::switch_tone`).
- **Chip** for badges ("Installed", "In use").
- **Banner** for messages tied to a surface: a neutral surface, one solid
  disc in the tone, a title that says what happened, and the fix. Amber asks
  for something; red is for loss. **Status line** for results next to the
  control that caused them, and **working line** (a spinner and words) while
  it works.
- **Card** and **sheet** for grouped and floating content.
- **Progress bar** and **spinner** for determinate progress and activity. The
  track of the bar shows on the page itself, so what is left can be seen too.
- **Waterline steps** (`kit::waterline_steps` with `Horizon::progress`) for
  first-run setup: the sun travels along the waterline, one step at a time.
- **Empty state** that says what will appear and how to make it appear.
- **Keycap** for shortcuts, shown with the same glyphs in both languages.

Keyboard focus draws a two-point ring in the focus colour around the control. A
control that has no fill of its own, or only a see-through one, also takes an
opaque fill while focused, so the ring never floods its words: the hover fill
and ink, or Highlight and HighlightText under system colours. There the ring
itself takes the text colour, because a primary button is filled with Highlight
already. An unselected segment takes the track's colour instead, so focus never
looks like a second selection. Every kit builder and every hand-built focusable
control uses `kit::focus_look` for this.

## Layout model

### Floating panel

From top to bottom: the drag grip, the header, what you read, the waterline,
and the controls in the water.

- **Header**: the mark, the state in words and the meeting clock ("Listening
  12:48"), or "Freely" before a meeting. The clock runs from the press on
  Start, so the first state is "Starting audio…", never "Listening". A longer
  state has a short form for a narrow row ("Reconnecting audio…", then
  "Reconnecting…"). Only a real problem colours the state and gives it an icon.
  A pause that the person chose is none, a pause because the computer slept is.
  The strip says the same state in the same words. A meeting that broke off
  says "Stopped", never "Unable to start". On the right, always in this order:
  Privacy, Settings (before a meeting), Actions, Collapse and Hide. The header
  never wraps; words give way to icons first. Privacy stays out of the header
  until the first setup is done, unless it is already on: "off" beside a
  crossed-out shield is no greeting.
- **Footer**: controls float in the water. Before a meeting: Back or a quiet
  promise on the left, the one primary action on the right. In a meeting:
  Pause, You, Others, where the audio goes if it leaves the computer and, on
  the far right, End meeting….
- **One frame for both apps.** `ui/page.rs` holds the parts of a page: its
  words, rows, the list that ends on whole lines, the water with one primary
  button. The Mac panel and the Windows window (`windows_app/view/page.rs`)
  build every page from them. On Windows the window has no grip: the header is
  its first row, with the page's headline or the state of the meeting at the
  left and the same tools at the right.
- **What gives way.** When the water is too narrow, words beside the buttons
  leave first, then the other button moves to the end of the page; the primary
  button and the way back never leave. A list never ends with a heading, the
  top edge of a card, a half line or half a control, and with increased
  contrast it never cuts the outline of a row. Where the rows of two columns
  overlap, no edge suits both, and an empty strip of a row is left rather than
  half a word. At the top edge the lines of a row go together with its title,
  unless that would leave more than a quarter of the list empty. The same holds
  where the page itself moved the list, for example to a control that Tab
  reached, whose focus ring always shows whole. Settings pages end like lists:
  a row that would be cut is left out (`page::block`), and a tall one ends
  after one of its parts. A row that holds a list is not one part: its own rows
  say where the page may end. A row that grows when it is pressed, by a question
  or an error, comes into sight with all that opened (`page::show_here`). A bar
  at the edge shows that a list goes on. A line that says what the choices add
  up to stays over the list while it scrolls (`page::list_under`), and so do the
  names of two lists that stand beside each other. In a low or narrow panel, and
  while the page has a message, they scroll with their rows.
- **Long names.** A name such as publisher/model-name-q4 breaks after a slash
  or a hyphen and fills its first line (`prose::name`). It is never cut off,
  because names often differ only at their end. The name of a button that is
  wider than its card takes a second line.
- **The keyboard is in sight.** Tab goes to controls below the edge as well, and
  the page follows (`page/follow.rs`). A click never moves the page.
- **Sizes.** On the Mac the panel opens at 720×520 and can be made as small as
  520×360. On Windows it opens at 640×460 (640×500 for the first setup), can be
  made as small as 360×280, and its strip is 480×108.

### Meeting

- **Composer** first: one field with one button inside, always in the same
  place. The button says what pressing it does: Hint while the field is empty,
  Ask once something is typed, Stop while an answer is written. Return sends
  typed words and does nothing in an empty field; the Hint shortcut is named
  in the placeholder, because a hint can cost a request. Words that were sent
  leave the field and come back if the request is refused, also when an
  automatic answer starts at the same moment. A narrow field has a shorter
  placeholder. In Russian the button's column is
  144 points wide instead of 112, up to 150 percent text, so its words and its
  icon fit. On Windows, where a window can be 360 points wide, the button is its
  icon alone once the field would have no place for a word. One line of words
  stands in the middle of the field.
- **Views and quick asks** share the next row: Answer and Transcript on the
  left; What to say, Clarify, Summary and Ask about screen on the right, as
  sunrise pills. They become icons, then drop out from the right; all of them
  stay in Actions.
- **Asking opens Answer**, because the person asked for it. **An answer nobody
  asked for never takes the screen**: it marks the Answer tab with "New
  answer".
- **Answer**: who asked and what ("Others asked", "You asked" or the command),
  its time, and Copy, Pin and More detail on that line; then the lead in the
  lead size, the support, and points with sunrise dots. The first line is the
  lead, however long it is and whatever follows it: people say it aloud while
  the rest is written, so its size never changes under their eyes. The request
  asks for one short line that stands on its own. Words between a pair of `**`
  are semibold and the marks are faint, so what is selected and copied is still
  the exact text. Presentation leaves the marks out and shows a link by its
  words only. No card, and lines no longer than about 68 characters. Earlier
  words never move while the answer is written; "Thinking…" stands where the lead will
  appear. In a low window the page moves down to an answer as it begins, and
  stays where the person scrolls. A finished answer ends with More detail and
  Ask a follow-up. A failed one says what happened before anything else, with
  Try again as the filled button. A stopped one says "Stopped" and offers Ask
  again. While an answer is pinned, the page says that a newer one is being
  written, is ready or failed, and only a ready one is called new. A failed one
  offers Try again there, and on the strip as well. "Show the new answer" goes to
  it and leaves the pin where it is. Colour is for who speaks and for commands:
  a question itself is in ink or muted, never in the sunrise.
- **Copy** turns its icon into a check for a moment, wherever it is pressed.
- **Text ends on whole lines.** The sky has no single colour to fade into, so
  a line that the edge would cut is left out, and a round "Read on" button
  shows that the text goes on. The button never lies on words and stands in line
  with its neighbours: beside the last line in a wide panel, otherwise at the
  end of the live line or, without one, with the answer's tools. Where the tabs
  scroll together with the page it is in their row. If that has no room either,
  the Mac sets it at the foot of the page and Windows draws the bar of a list. A
  button that means nothing without the words over it leaves with them, outline
  and all, and the plate of code shows only with a line in it.
- **Live line**: in Answer, one quiet line above the voices with the newest
  words of the call. Pressing it opens Transcript. It is the first thing to go
  when the window is low.
- **Transcript**: a column for the speaker and time, one text edge for the
  words. Others are in ink because you need their words; yours are muted. The
  live turn has a soft plate and its unsettled words are mint. A long turn
  keeps its speaker beside the first visible line. The latest question from
  Others offers "Answer this", and again when they ask it again. "Jump to
  latest" appears once the page is scrolled away from the end. From then on the
  first line in sight stays where it is, however much is said meanwhile. What
  was not heard is a turn too: its side and time, then "9 seconds were not
  heard" in small muted words.
- **Messages** stand between the composer and the views and never move the
  composer. One shows at a time, the most serious first; the rest wait behind a
  count. In a low window (under 500 points at 100 percent) they are one or two
  lines instead of a pane. Two sides that stopped are one message with one Try
  again, and "Go on without" puts it aside here and in the strip. A side that
  falls silent for long is asked about, never called an error. "Not enough
  conversation yet" leaves by itself once more was said. The button that closes
  a message is called Dismiss. A question that waits for its answer, such as
  "Stop sending audio?", comes before every message. A message does not repeat a
  button that stands in the water, such as Resume after sleep. The note that a
  screenshot may still show Freely can be closed for the meeting, returns when
  Privacy is switched on again, and is never counted. While the message about a
  stopped side is in view, the header goes on saying Listening. The strip and
  the screen reader's status name the side.
- **Footer**: Pause, or a mint Resume that takes the same room, so pausing
  moves nothing; then You and Others as switches for the two sources. On, they
  show their icon in the colour of their bars. Off, or while the meeting is
  paused, the icon is crossed out and the word is muted. A side in trouble
  shows a warning with a word and opens its fix. While audio leaves the
  computer, "Sending audio to Deepgram" stands beside them and offers to stop.
  After that Pause goes, because nothing is heard any more, and questions about
  what was said still get their answers. End meeting… is at the far right, in
  ink with a red icon: red words are for the button that deletes. When the row
  gets narrow, End meeting… becomes End… first, then the sentence becomes
  "Audio to Deepgram", then the two sides, Pause and End keep their icons only.
  The name of the service is the last word to go.
- **Nothing heard yet** is said in the middle of the page, and never as an
  error at once: "Getting ready to listen" with what the wait is for, "Listening
  for the first words", then "The call is silent so far" with a way to the
  system settings. If no audio arrives at all, the page says so with its fix.
- **A meeting that only transcribes** has no composer, no Answer tab, no quick
  asks and no sun.
- **The sun stands for the answer in sight.** End, the screen question and
  Presentation cover the answer, so they have no sun of their own.
- **Settings during a call** (languages, hiding for display sharing) turn the
  panel into the strip, so the call stays in sight and in reach. Closing them
  brings the full panel back.
- **If the meeting breaks off**, the state is "Stopped" and one message says
  what happened, what is left of it and what to do. On Windows the meeting stays
  on screen, and End saves what was said. The Mac goes back to Prepare, where
  that text can be copied until Freely quits. It is kept in memory only. Nothing
  that no longer works is offered.

### Compact strip

One row: state and clock; Pause, You and Others, and a cloud while audio leaves
the computer; Hint; then Privacy, Actions, Expand and Hide, and End set apart
from them. Below it one line in the reading size: what the person asked for
comes first (its refusal, its failure or its first sentence with a chevron that
opens the rest), then a lasting problem with its fix, then the newest words with
their speaker. A side that stopped and a call that is not heard can be put
aside: the line then goes to the words, and the side keeps its mark. A finished
answer gives the line back to the conversation when it goes on, and leaves a
sunrise mark that shows it again. Asking from the strip keeps the strip. Hint
turns into Stop while an answer is written. The voices run along the waterline
underneath.

Actions need more room than the strip has, so they open the panel. Closing them
brings the strip back, and so does a command whose result the strip can show.

While Freely Presentation shows something, "Presenting" stands after the
sources in the colour of success, and in amber once its window is gone. It
opens the Presentation page, which says what others see.

### Setup and preparation

First-run setup is a short flow: Welcome, Audio, Transcription, AI answers,
Review. Both platforms number all five steps, Welcome included: "Step 2 /
5" ("Шаг 2 / 5") is Audio. Each page asks one question, has the recommended
choice preselected, and shows its place on the waterline. Every row of Review
opens its step once more. The way on is then called Back to review (Вернуться к
проверке) and replaces the other way back, because both would lead to the same
page.

Returning users see one page that says "Ready when you are" and four rows on
the open page, separated by hairlines: Audio, Transcription, AI answers and
Meeting notes, each with its current value. The whole row opens, and its
choices are a page of their own with Done and Start meeting in the water. Done
has a check mark; an arrow belongs to Back. In a row the name is muted and the
value is in ink, because the names never change. Screen readers hear both, as
"Audio: MacBook Pro Microphone · Zoom", and "Change" as the help. Silence means
ready: there are no "Ready" badges, and only a problem speaks, in its own row,
with its fix. When the meeting cannot start, the footer says why in the place
of its promise. In a transcription-only meeting the AI answers row says Off
(Выкл.) and the sun does not wait.

A download never holds the setup up: Continue works as soon as it runs, and
only Start waits for it, with the progress in its row. The first download is a
fact, not a warning. One that failed or was stopped says so in the row of its
model. If exactly one known call app is open, it is chosen once; otherwise the
review says "Only you" and offers the choice. Whoever takes Freely's speech
language, on this computer or in the cloud, shows the same language control.
Only the first press of a double click counts on the pages of a flow, so nobody
agrees to a page they have not seen.

Meeting notes open without AI answers too, from Prepare and from Review. The
page then says that only AI answers use them.

Starting is a calm page that says what is happening, with a way to cancel. A
failed start becomes the headline of the page, with its fix below. Without any
source the start is held back: "Choose a microphone or meeting audio". Cloud
transcription asks once for each meeting, in three rows: What is sent, Where
and Until when, with the provider's real name.

### Connecting an AI or a speech service

A connection is made in steps, and each page asks one thing: whose key, the
key itself, which model. The headline is the question, one sentence says what
it is for, and Back undoes one step. A page that is finished closes itself and
returns to where it was opened from, unless it has something to say that must
be read. While a check runs, the primary button keeps its place and says
Checking….

- What a connection costs, who receives the words of a call and where the key
  is kept stand as single lines beside the decision, never in a box and never
  behind a link.
- Each way to connect says what a person must already have (a subscription, a
  paid key, an app on this computer) and links to the official page to get it.
  Under an empty key field that link is Get a key (Получить ключ). Both apps
  open the same addresses (`connections/official_page.rs`).
- The button that checks or connects waits until all it needs is there, and the
  words beside it name what is missing first ("Enter the key first").
- Where a test costs nothing, the first model that can answer is suggested.
  Where it can cost, the person chooses.
- A result stands beside what it is about: a refused key under the key, a
  server that does not answer under its address. It scrolls into sight, and
  the keyboard goes to the field that can fix it, once. It goes when that field
  is changed.
- What was typed stays until the page closes. A key leaves its field with the
  check and is never shown again. If the check failed for another reason than
  the key, the page still holds it: its row says "Entered, not saved yet" and
  offers Use another key. It is forgotten when the page closes or its service
  changes. A saved key that was put aside comes back with Use the saved key.
- A list of models that needs more than one page has a field over it that
  narrows it down (`ui/model_list.rs`), and its pages turn above the rows. The
  model in use comes first, so the list opens with it in sight. Another choice
  moves no row. An API key also takes an exact name that is not in the list,
  and tests it.
- The place where a service processes audio has a name, not a code ("Global"),
  and a page of its own: "Where is the audio processed?"
- What a person has to agree to, such as possible charges on a plan, is the last
  thing on the page, right over the button it unlocks. A long page moves to it
  once a model is chosen.
- A key that Freely no longer uses and could not remove is named, with one
  button that removes it.
- Disconnect is last, asks first and says what is forgotten.

### Notes, instructions and the screen

Meeting notes are one page with two labelled fields. The room left is shown
only when it runs short, in the same words everywhere (`ui/text_room.rs`). What
is written counts as soon as the page closes, like the choices behind the other
rows of Prepare. Done and Start meeting stand in the water; in the guide it is
Back to review. Only words that are too long, or not composed to the end, ask
whether to go on editing or to discard them.
Instructions and profiles are a Settings page: rows to choose from, the text
under its own name, and one place that says whether it is saved: "Saved" while
nothing differs, and Save waits, then "Not saved yet". The name of a profile is
one line. While they are edited, Back and Save stand in the foot of the window,
and the page scrolls behind it.

Asking about the screen is a page of the meeting. The composer stays, and the
tabs and the controls in the water give way to a question as the headline and
Back with one action. The person sees the exact picture and who receives it
before anything is sent. Approvals run out after a while, and the page then
lists the windows and displays anew instead of ending with an error. An answer
that was finished stays under the page while the next picture is chosen.
Presentation works the same way, and while it runs
one line under the answer says what others see. A start that fails after the
page was closed says so on that line. An error there can be closed, and goes
by itself when the answer or the output it was about has changed.

The Freely Presentation window is for other people. It has no controls: a flat
canvas, the picture, never covered, and the answer beside or under it,
whichever leaves the picture larger. When nothing is shown it says so.

### Ending a meeting

"End this meeting?" is a page, not a dialog: a picture of the whole call with a
sun for every finished answer, its length and the number of answers in words,
then "What should Freely save?" (Transcript, Summary or Don't save) and the
file format. A summary that is written joins the transcript in one file; it
never replaces what was chosen. One that covers only an earlier part of the
meeting says which part, with "Write a new one" (Написать новые) beside it. A
saved file begins with its name, the day, the time and the length of the
meeting. One sentence says what happens to the rest, and screen readers hear
it with the choices. While audio leaves the computer, the page says so beside
the length, and at large text under the choices, which come first. Keep
meeting running (Не завершать) is at the left. The button at the right names
the outcome: Save and end in mint, End without saving in red when something
would be lost, and End meeting when nobody has spoken. A failed save keeps the
meeting running and says so. At large text the page has no second heading and
the choices say it themselves (Save the transcript, Save the summary, Don't
save), so the chosen one stays in sight. While the meeting ends, the page says
"Ending the meeting…" over the voices that lie down.

### Settings

Sections are listed once, in one order, with the same names in the Actions
palette, the window title and the navigation: General, Sound and
transcription, AI answers, Context and instructions, Privacy, Diagnostics,
About and updates (Основные, Звук и расшифровка, Ответы ИИ, Контекст и
инструкции, Защита, Диагностика, О Freely и обновления).

Each page starts with its title. Below it are groups: a small heading over one
card, and in the card rows separated by hairlines. A row has its label at the
left with at most one short line of help under it, and its control at the
right. Help says only what changes a decision. Consent, billing and privacy
facts stay in full. Whatever disconnects or deletes is last in its group, asks
first and says what is lost.

Sound and transcription follows Prepare: first what Freely hears, with the
small refresh icon beside Meeting audio, then transcription. What a model is
doing stands in its own row. AI answers starts with the connection in use: who
gets what, the model with its recipient and the chip "In use" (Используется),
then "Connect another AI", which unfolds the other ways with the same short
lines as on Prepare. How answers behave comes next, the answer language last.

The navigation starts at the text edge of the
page. At large text it shows icons at fixed places, and the title of the page
carries the name.

### Actions

A sheet over the panel with the search field in focus. Rows are grouped, AI
commands carry the sunrise icon, and shortcuts are at the right. The sheet uses
the height of the window up to 40 rem, and rows that go on under its foot sink
into it. A sheet that is narrow for its text says only "Search" and puts the
keys under a name that has no room beside them. An action that cannot run now
stays in the list with its reason in the row. One that loses something asks in
its own row: the first press turns the row into the question, and the second
runs it.

## Keyboard

- Return activates the primary action of a page, also from a field with a
  single line. It never answers an approval, a consent or a question that
  deletes. Enter and Space activate the focused control.
- A click leaves the keyboard with the page, so Return goes on doing what its
  keycap shows. When a page or a field goes away, the keyboard returns to the
  page.
- Escape closes the innermost layer first: a selection, a popover, the
  Actions palette, a picker, an editor or the end confirmation. At the base
  layer the Mac panel hides; on Windows, Escape never resizes or hides the
  meeting window, and Collapse is an explicit command.
- Undo and redo work with the system's own keys in every field, except that a
  field for a secret key remembers nothing. On the Mac the first Undo after a
  question was sent brings its words back.
- Shortcuts appear as keycaps next to the commands they trigger.

## Words

Use one name for each thing in both languages, everywhere and in both apps. The
two sources are Microphone (You) and Meeting audio (Others); the transcript, on
screen and in saved files, calls the two sides You and Others.

| Concept | English | Русский |
| --- | --- | --- |
| The meeting | meeting | встреча |
| Speech to text | transcription | расшифровка |
| The text of a meeting | transcript | транскрипт |
| Speech to text by a provider over the network | cloud transcription; Cloud: provider when one is named | облачная расшифровка; Облако: provider, если он известен |
| Ending cloud transcription for the rest of a meeting | Stop sending audio | Остановить отправку звука |
| The local model | speech model | модель речи |
| Your side of the call | Microphone (You) | Микрофон (Вы) |
| The other side of the call | Meeting audio (Others) | Звук встречи (Собеседники) |
| Neither of them is chosen | Choose a microphone or meeting audio | Выберите микрофон или звук встречи |
| What a meeting is doing | Starting audio…; Listening; Waiting for audio; Paused; Reconnecting audio…; Ending… | Подключаем звук…; Слушаю; Ждём звук; Пауза; Восстанавливаем звук…; Завершаем… |
| Audio that leaves the computer | Sending audio to Deepgram, in a narrow row Audio to Deepgram | Звук уходит в Deepgram, в узкой строке Звук: Deepgram |
| AI features | AI answers | Ответы ИИ |
| AI answers in a transcription-only meeting | Off | Выкл. |
| A meeting without AI answers | Transcription only | Только расшифровка |
| A setup step's place, Welcome as step 1 | Step N / 5 | Шаг N / 5 |
| A row on Prepare, as its name says it | Audio: its value, then Done · Audio | Звук: значение, затем Готово · Звук |
| Leaving a meeting without a file | Don't save | Не сохранять |
| Keeping both texts in one file | Save transcript and summary | Сохранить транскрипт и итоги, в тесной строке Сохранить всё в файл |
| Asking about an answer | Ask a follow-up | Спросить по ответу |
| The quick ask about what was said | Clarify | Уточнить |
| The question field when it is narrow | Ask anything | Ваш вопрос |
| What a question about the screen sends | picture | кадр |
| Closing a message | Dismiss | Закрыть |
| An answer that arrived while another view was showing | New answer | Новый ответ |
| Waiting for the first word of an answer | Thinking… | Думаем над ответом… |
| Asking again after a failure | Try again | Повторить |
| A meeting that broke off | Stopped, in the message The meeting stopped unexpectedly | Прервана, в сообщении Встреча прервалась |
| Edited text on a Settings page | Saved; Not saved yet | Сохранено; Ещё не сохранено |
| A provider set up for AI answers | connection | подключение |
| The connection that answers now | In use | Используется |
| Billing with a key | OpenAI gets the parts of the call an answer needs and bills them as API use | OpenAI получает части разговора, нужные для ответа, и берёт за это плату как за API |
| Excluding Freely from captures | Privacy | Защита |
| Hiding every window while the whole display is shared | Hide Freely for full-display sharing | Скрыть Freely для показа всего экрана |
| The report about a problem | Save diagnostics… | Сохранить диагностику… |
| Capturing everything the computer plays | All system audio: Everything this Mac plays, including notifications (this PC on Windows) | Весь системный звук: Любой звук Mac, включая уведомления (компьютера в Windows) |
| The Command palette | Actions | Действия |
| Panel opacity choices | See-through 76%, Balanced 85%, Solid 100% | Прозрачная 76%, Средняя 85%, Непрозрачная 100% |
| Answer length | about N words | около N слов |

Write states as short words ("Listening", "Paused", "Waiting for audio"),
actions as verbs ("Try again", "Show in Finder"), and errors as what happened
plus what to do. Avoid internal terms such as session, route, slug,
manifest or token in user-facing text.

## Accessibility checklist

- Every interactive control has an accessibility marker whose name matches
  its visible words; icon-only controls carry the full name.
- State is announced as a value, and progress is announced in steps, not
  on every tick.
- A question, an error or an outcome that appears without moving the focus
  is announced once, in the words on screen. An error interrupts; anything
  else waits its turn.
- Focus is always visible, and Tab order follows reading order.
- Nothing relies on colour alone, hover alone or motion alone.
- Layouts are checked at 100 and 200 percent text, in both languages, in
  light, dark and high-contrast appearances.
