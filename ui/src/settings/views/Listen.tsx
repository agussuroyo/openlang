// What OpenLang listens to, and the system pages that allow it.
import { usePlatform } from '../../shared/platform';
import { commands } from '../../shared/tauri';
import type { PrivacyPane } from '../../shared/types';
import { Switch } from '../components/Controls';
import { Group, LinkRow, Row } from '../components/Layout';
import { useStore } from '../useSettings';

const PRIVACY: Record<PrivacyPane, [string, string]> = {
  system_audio: ['System audio', 'Needed to hear films and calls.'],
  microphone: ['Microphone', 'Needed to hear your voice.'],
};

export function Listen() {
  const { snapshot, settings: s, save, report } = useStore();
  const { privacy, isMac } = usePlatform();

  const toggle = (id: string, on: boolean) => {
    const next = s.sources.filter((x) => x !== id);
    if (on) next.push(id);
    if (next.length) void save({ sources: next });
  };

  return (
    <>
      <Group title="Sources" note="Keep at least one source on.">
        {snapshot.sources.map(({ descriptor: d }) => (
          <Row key={d.id} title={d.name} note={d.summary}>
            <Switch
              checked={s.sources.includes(d.id)}
              onChange={(on) => {
                toggle(d.id, on);
              }}
            />
          </Row>
        ))}
      </Group>
      {privacy.length > 0 && (
        <Group
          title="Permissions"
          note={
            isMac
              ? 'macOS asks the first time each source is used.'
              : 'Windows blocks the microphone while its privacy setting is off.'
          }
        >
          {privacy.map((pane) => (
            <LinkRow
              key={pane}
              title={PRIVACY[pane][0]}
              note={PRIVACY[pane][1]}
              onClick={() => {
                commands.openPrivacy(pane).catch(report);
              }}
            />
          ))}
        </Group>
      )}
    </>
  );
}
