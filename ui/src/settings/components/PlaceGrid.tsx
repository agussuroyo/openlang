// Where a floating window sits: nine spots on a small screen, or wherever it was dragged.
import type { Edge, Floating, Place } from '../../shared/types';
import { commands } from '../../shared/tauri';
import { useStore } from '../useSettings';
import { InfoRow } from './Layout';

const EDGES: Edge[] = ['start', 'middle', 'end'];
const SPOTS = [
  ['Top left', 'Top center', 'Top right'],
  ['Left', 'Center', 'Right'],
  ['Bottom left', 'Bottom center', 'Bottom right'],
];
const LABELS: Record<Floating, string> = { caption: 'Subtitle position', island: 'Controls position' };

export function PlaceGrid(props: { window: Floating; place: Place }) {
  const { place } = props;
  const { report } = useStore();
  return (
    <InfoRow
      title="On screen"
      note={place.kind === 'custom' ? 'Placed by dragging.' : 'Pick a spot, or drag it on screen.'}
    >
      <div
        role="group"
        aria-label={LABELS[props.window]}
        className="grid aspect-16/10 w-34 flex-none grid-cols-3 gap-0.75 rounded-[10px] bg-fill-2 p-1"
      >
        {SPOTS.map((line, y) =>
          line.map((spot, x) => {
            const h = EDGES[x] ?? 'middle';
            const v = EDGES[y] ?? 'middle';
            const on = place.kind === 'preset' && place.h === h && place.v === v;
            return (
              <button
                key={spot}
                type="button"
                title={spot}
                aria-label={spot}
                aria-pressed={on}
                onClick={() => {
                  commands.setPreset(props.window, h, v).catch(report);
                }}
                className="place relative rounded-[7px]"
              />
            );
          }),
        )}
      </div>
    </InfoRow>
  );
}
