// Whether finished lines are saved, for how long, and removing them all.
import { useState } from 'react';
import { Button } from '../../shared/Button';
import { Confirm } from '../../shared/Confirm';
import { commands } from '../../shared/tauri';
import { Select, Switch } from '../components/Controls';
import { Group, InfoRow, Row } from '../components/Layout';
import { useStore } from '../useSettings';

const KEEP: [string, string][] = [
  ['1', '1 day'],
  ['7', '1 week'],
  ['30', '30 days'],
  ['90', '90 days'],
  ['365', '1 year'],
];

export function History() {
  const { settings: s, save, report } = useStore();
  const [cleared, setCleared] = useState(false);
  const history = s.history;
  // A value set by hand in the settings file still shows as itself.
  const keep: [string, string][] = KEEP.some(([v]) => v === String(history.keep_days))
    ? KEEP
    : [[String(history.keep_days), `${String(history.keep_days)} days`], ...KEEP];

  const deleteAll = () =>
    commands.historyDeleteAll().then(() => {
      setCleared(true);
    }, report);

  return (
    <>
      <Group>
        <Row title="Save history" note="Finished sentences and their translations, without audio.">
          <Switch checked={history.save} onChange={(v) => void save({ history: { ...history, save: v } })} />
        </Row>
        <Row title="Keep sessions for" note="Older sessions are removed when OpenLang starts.">
          <Select
            options={keep}
            value={String(history.keep_days)}
            onChange={(v) => void save({ history: { ...history, keep_days: Number(v) } })}
          />
        </Row>
      </Group>
      <Group note="History stays on this computer and is never sent anywhere.">
        <InfoRow title="Saved sessions" note="Read, copy or export what was said.">
          <Button onClick={() => void commands.showHistory()}>Open History</Button>
        </InfoRow>
        <InfoRow
          title="Delete all history"
          note={
            cleared
              ? 'All saved sessions were deleted.'
              : 'Removes every saved session. This cannot be undone.'
          }
        >
          <Confirm
            label="Delete all"
            confirm="Delete every session"
            onConfirm={() => {
              setCleared(false);
              return deleteAll();
            }}
          />
        </InfoRow>
      </Group>
    </>
  );
}
