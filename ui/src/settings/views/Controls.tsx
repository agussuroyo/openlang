import { usePlatform } from '../../shared/platform';
import type { IslandMode } from '../../shared/types';
import { Select, Switch } from '../components/Controls';
import { KeyRecorder } from '../components/KeyRecorder';
import { Group, InfoRow, Row } from '../components/Layout';
import { PlaceGrid } from '../components/PlaceGrid';
import { useStore } from '../useSettings';

// A Record, so a new Rust variant fails the typecheck until it has a label.
const MODES = Object.entries({
  always: 'Always',
  hide_listening: 'Hide while listening',
  problems: 'Only when action is needed',
} satisfies Record<IslandMode, string>) as [IslandMode, string][];

export function Controls() {
  const { snapshot, settings: s, save } = useStore();
  const { trayName } = usePlatform();
  return (
    <>
      <Group>
        <Row title="Show controls">
          <Select
            options={MODES}
            value={s.island_mode}
            onChange={(v) => void save({ island_mode: v as IslandMode })}
          />
        </Row>
        <Row title="Sound bars" note="Three bars on the controls move with what OpenLang hears.">
          <Switch checked={s.sound_bars} onChange={(v) => void save({ sound_bars: v })} />
        </Row>
      </Group>
      <Group title="Position">
        <PlaceGrid window="island" place={s.island_place} />
      </Group>
      <Group title="Shortcut">
        <InfoRow
          title="Start or stop"
          note={
            snapshot.hotkey_works
              ? `Works in any app, or use OpenLang in ${trayName}.`
              : 'Another app uses this shortcut. Press it to choose another.'
          }
        >
          <KeyRecorder value={s.hotkey} onChange={(v) => void save({ hotkey: v })} />
        </InfoRow>
      </Group>
    </>
  );
}
