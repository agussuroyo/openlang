// How subtitles look and where they sit. A still frame shows the real look while its controls change.
import { useState } from 'react';
import type { SubtitleShow, SubtitleStyle } from '../../shared/types';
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

function Preview({ size, show, backdrop }: { size: number; show: SubtitleShow; backdrop: boolean }) {
  return (
    <div
      aria-hidden="true"
      className="sticky top-0 z-10 flex aspect-16/6 items-end justify-center rounded-row bg-screen p-4"
    >
      <p
        className={`flex flex-col items-start gap-[.35em] rounded-(--backdrop-radius) p-1.5 text-start leading-[1.3] font-semibold text-white [text-shadow:var(--sub-shadow)] ${backdrop ? 'bg-(--backdrop)' : ''}`}
        style={{ fontSize: `${size}px` }}
      >
        {show !== 'translation' && <span className="opacity-85">Where is the nearest station?</span>}
        {show !== 'original' && <span>Di mana stasiun terdekat?</span>}
      </p>
    </div>
  );
}

export function Subtitles() {
  const { settings: s, save, report } = useStore();
  const [size, setSize] = useState(s.subtitle.text_size);
  const saveSubtitle = (change: Partial<SubtitleStyle>) =>
    void save({ subtitle: { ...s.subtitle, ...change } });

  return (
    <>
      <Preview size={size} show={s.subtitle.show} backdrop={s.subtitle.backdrop} />
      <Group title="Look">
        <div className="flex flex-col gap-2.5 px-4 pt-3.5 pb-4">
          <Slider
            label="Text size"
            min={11}
            max={40}
            value={s.subtitle.text_size}
            unit="px"
            onInput={setSize}
            onCommit={(v) => {
              saveSubtitle({ text_size: v });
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
