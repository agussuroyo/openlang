// How subtitles look and where they sit. A still frame shows the real look while its controls change.
import { useState } from 'react';
import { speakerLabel } from '../../shared/speakers';
import type { Speakers, SubtitleShow, SubtitleStyle } from '../../shared/types';
import { Segmented, Switch } from '../components/Controls';
import { Group, Row } from '../components/Layout';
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

function PreviewTurn(props: { turn: (typeof SAMPLE)[number]; show: SubtitleShow; labelled: boolean }) {
  const { turn, show, labelled } = props;
  const label = labelled && <span className="me-[.5em] text-[.72em] opacity-75">{turn.speaker}</span>;
  return (
    <>
      {show !== 'translation' && (
        <span className="opacity-85">
          {label}
          {turn.original}
        </span>
      )}
      {show !== 'original' && (
        <span>
          {show === 'translation' && label}
          {turn.translation}
        </span>
      )}
    </>
  );
}

function Preview(props: { size: number; show: SubtitleShow; backdrop: boolean; speakers: Speakers }) {
  const labelled = props.speakers !== 'off';
  const turns = labelled ? SAMPLE : SAMPLE.slice(-1);
  return (
    <div
      aria-hidden="true"
      className="sticky top-0 z-10 flex aspect-16/6 items-end justify-center rounded-row bg-screen p-4"
    >
      <div
        className={`flex flex-col items-start gap-[.5em] rounded-(--backdrop-radius) p-1.5 text-start leading-[1.3] font-semibold text-white subtitle-ink ${props.backdrop ? 'bg-(--backdrop)' : ''}`}
        style={{ fontSize: `${props.size}px` }}
      >
        {turns.map((turn, i) => (
          <p
            key={turn.speaker}
            className={`flex flex-col items-start gap-[.35em] ${i < turns.length - 1 ? 'opacity-55' : ''}`}
          >
            <PreviewTurn turn={turn} show={props.show} labelled={labelled} />
          </p>
        ))}
      </div>
    </div>
  );
}

export function Subtitles() {
  const { snapshot, settings: s, save, saveIn, report } = useStore();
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
        <div className="flex flex-col gap-2.5 px-4 pt-3.5 pb-4">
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
        </div>
        <div className="flex flex-col gap-2.5 px-4 pt-3.5 pb-4">
          <span className="text-sm font-medium">Show</span>
          <Segmented
            label="Show"
            options={SHOW}
            value={s.subtitle.show}
            onChange={(v) => {
              saveSubtitle({ show: v });
            }}
          />
        </div>
        <div className="flex flex-col gap-2.5 px-4 pt-3.5 pb-4">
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
        </div>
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
        <PlaceGrid window="caption" place={s.caption_place} onError={report} />
      </Group>
    </>
  );
}
