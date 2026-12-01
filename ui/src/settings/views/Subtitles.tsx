// A still frame shows the real look of subtitles while their controls change.
import { useState } from 'react';
import { speakerLabel } from '../../shared/speakers';
import '../../shared/subtitle.css';
import type { Speakers, SubtitleShow, SubtitleStyle } from '../../shared/types';
import { Segmented, Switch } from '../components/Controls';
import { Group, Row, Stack } from '../components/Layout';
import { PlaceGrid } from '../components/PlaceGrid';
import { Slider } from '../components/Slider';
import { useStore } from '../useSettings';

const SHOW: [SubtitleShow, string][] = [
  ['both', 'Both'],
  ['translation', 'Translation'],
  ['original', 'Original'],
];

const SPEAKERS: [Speakers, string, string][] = [
  ['off', 'Off', 'Lines show no names. Nothing extra runs.'],
  ['labels', 'Labels', 'Light. Shows who talks, so you can tell people apart.'],
  [
    'separate',
    'Separate voices',
    'Also splits two people who talk at once. Uses more CPU only while they overlap.',
  ],
];

// Two people talking, as the caption shows them: the turn before dimmed above the newest.
const SAMPLE = [
  {
    speaker: speakerLabel({ kind: 'person', number: 1 }),
    original: 'Where is the nearest station?',
    translation: 'Di mana stasiun terdekat?',
  },
  {
    speaker: speakerLabel({ kind: 'person', number: 2 }),
    original: 'Two streets down, on the left.',
    translation: 'Dua jalan lagi, di sebelah kiri.',
  },
];

function Preview(props: { size: number; show: SubtitleShow; backdrop: boolean; speakers: Speakers }) {
  const labelled = props.speakers !== 'off';
  const turns = labelled ? SAMPLE : SAMPLE.slice(-1);
  return (
    <div
      aria-hidden="true"
      className="sticky top-0 z-10 flex aspect-16/6 items-end justify-center rounded-row bg-screen p-4"
    >
      <div
        data-show={props.show}
        className={`flex flex-col items-start gap-(--sub-gap) rounded-(--backdrop-radius) p-(--sub-pad) text-start leading-(--sub-line) font-semibold text-white subtitle-ink ${props.backdrop ? 'bg-(--backdrop)' : ''}`}
        style={{ fontSize: `${props.size}px` }}
      >
        {turns.map((turn, i) => {
          const label = labelled ? turn.speaker : undefined;
          return (
            <div
              key={turn.speaker}
              className="turn"
              data-role={i < turns.length - 1 ? 'previous' : 'current'}
            >
              <p className="original">
                <span data-label={label}>{turn.original}</span>
              </p>
              <p className="translation">
                <span data-label={label}>{turn.translation}</span>
              </p>
            </div>
          );
        })}
      </div>
    </div>
  );
}

export function Subtitles() {
  const { snapshot, settings: s, save, saveIn } = useStore();
  // Separation needs a separator; the Rust side turns a saved 'separate' into 'labels' without one.
  const speakers = SPEAKERS.filter(([value]) => value !== 'separate' || snapshot.separates);
  // The size while the slider moves; the saved one otherwise, so a change from elsewhere shows.
  const [dragged, setDragged] = useState<number | null>(null);
  const size = dragged ?? s.subtitle.text_size;
  const saveSubtitle = (change: Partial<SubtitleStyle>) => void saveIn('subtitle', change);

  return (
    <>
      <Preview size={size} show={s.subtitle.show} backdrop={s.subtitle.backdrop} speakers={s.speakers} />
      <Group title="Look">
        <Stack>
          <Slider
            label="Text size"
            min={11}
            max={40}
            value={size}
            unit="px"
            onInput={setDragged}
            onCommit={(v) => {
              saveSubtitle({ text_size: v });
              setDragged(null);
            }}
          />
        </Stack>
        <Stack>
          <span className="text-sm font-medium">Show</span>
          <Segmented
            label="Show"
            options={SHOW}
            value={s.subtitle.show}
            onChange={(v) => {
              saveSubtitle({ show: v });
            }}
          />
        </Stack>
        <Stack>
          <span className="text-sm font-medium">Speakers</span>
          <Segmented
            label="Speakers"
            options={speakers.map(([value, text]) => [value, text])}
            value={s.speakers}
            onChange={(v) => void save({ speakers: v })}
          />
          <p className="text-[13px] leading-snug text-muted">
            {SPEAKERS.find(([value]) => value === s.speakers)?.[2]}
          </p>
        </Stack>
        <Row
          title="Background blur"
          note="A see-through panel behind the text, easier to read on bright video."
        >
          <Switch
            checked={s.subtitle.backdrop}
            onChange={(v) => {
              saveSubtitle({ backdrop: v });
            }}
          />
        </Row>
      </Group>
      <Group title="Behaviour">
        <Row title="Click through subtitles" note="Clicks go to the app underneath.">
          <Switch checked={s.click_through} onChange={(v) => void save({ click_through: v })} />
        </Row>
      </Group>
      <Group title="Position">
        <PlaceGrid window="caption" place={s.caption_place} />
      </Group>
    </>
  );
}
