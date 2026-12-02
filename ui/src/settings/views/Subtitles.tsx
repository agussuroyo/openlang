// A still frame shows the real look of subtitles while their controls change.
import { useState } from 'react';
import { layout, type Segment } from '../../caption/layout';
import { speakerLabel } from '../../shared/speakers';
import '../../shared/subtitle.css';
import { Turn } from '../../shared/Turn';
import type { Speakers, SubtitleShow, SubtitleStyle } from '../../shared/types';
import { Segmented, Switch } from '../components/Controls';
import { Group, Row, Stack } from '../components/Layout';
import { PlaceGrid } from '../components/PlaceGrid';
import { Slider } from '../components/Slider';
import { useStore } from '../useSettings';

// Records, so a new Rust variant fails the typecheck until it has a label.
const SHOW = Object.entries({
  both: 'Both',
  translation: 'Translation',
  original: 'Original',
} satisfies Record<SubtitleShow, string>) as [SubtitleShow, string][];

const SPEAKERS = Object.entries({
  off: ['Off', 'Lines show no names. Nothing extra runs.'],
  labels: ['Labels', 'Light. Shows who talks, so you can tell people apart.'],
  separate: [
    'Separate voices',
    'Also splits two people who talk at once. Uses more CPU only while they overlap.',
  ],
} satisfies Record<Speakers, [string, string]>).map(
  ([value, [label, note]]) => [value, label, note] as [Speakers, string, string],
);

// Two people talking, one sentence each.
const SAMPLE: [original: string, translation: string][] = [
  ['Where is the nearest station?', 'Di mana stasiun terdekat?'],
  ['Two streets down, on the left.', 'Dua jalan lagi, di sebelah kiri.'],
];

// The sample as the caption would show it (caption/layout.ts): who is told apart, which turns and labels.
function screenOf(speakers: Speakers, show: SubtitleShow) {
  const told = speakers !== 'off';
  const segments: Segment[] = SAMPLE.map(([original, translation], i) => ({
    id: String(i),
    rank: i + 1,
    origin: 'system',
    speaker: told ? { kind: 'person', number: i + 1 } : null,
    overlaps: [],
    original: { text: original, final: true },
    translation: { text: translation, final: true },
    at: 0,
  }));
  return layout(segments, told ? SAMPLE.length : 0, 0, show);
}

function Preview(props: { size: number; show: SubtitleShow; backdrop: boolean; speakers: Speakers }) {
  const { current, previous, labels } = screenOf(props.speakers, props.show);
  const turns = [
    { role: 'previous' as const, segment: previous, speaker: labels.previous },
    { role: 'current' as const, segment: current, speaker: labels.current },
  ];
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
        {turns.map(
          ({ role, segment, speaker }) =>
            segment && (
              <Turn
                key={segment.id}
                role={role}
                label={speaker ? speakerLabel(speaker) : undefined}
                original={segment.original?.text}
                translation={segment.translation?.text}
              />
            ),
        )}
      </div>
    </div>
  );
}

export function Subtitles() {
  const { snapshot, settings: s, save, saveIn } = useStore();
  const speakers = SPEAKERS.filter(([value]) => snapshot.speakers.includes(value));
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
            min={snapshot.text_size[0]}
            max={snapshot.text_size[1]}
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
