import { useState } from 'react';
// The engines that hear and translate: one list per kind; the engine in use shows its own settings below.
import type { Field as FieldInfo, ProviderInfo } from '../../shared/types';
import { commands } from '../../shared/tauri';
import { Badge, CommitInput, Select, Switch } from '../components/Controls';
import { Glyph } from '../components/Glyph';
import { Field, Group, Row, Words } from '../components/Layout';
import { provider, readiness } from '../providers';
import { useStore } from '../useSettings';

type Kind = 'stt' | 'translators';

function EngineList({ title, kind, list }: { title: string; kind: Kind; list: ProviderInfo[] }) {
  const { settings: s, save } = useStore();
  const active = provider(list, s[kind][0]);
  const pick = (id: string) => void save({ [kind]: [id, ...s[kind].slice(1).filter((x) => x !== id)] }, true);
  return (
    <>
      <Group title={title}>
        {list.map((p) => {
          const d = p.descriptor;
          const r = readiness(p);
          return (
            <label
              key={d.id}
              className="relative flex min-h-14 w-full cursor-pointer items-center gap-4 px-4 py-3 text-left has-focus-visible:outline-2 has-focus-visible:-outline-offset-2 has-focus-visible:outline-text [@media(hover:hover)]:hover:bg-fill-1"
            >
              <input
                type="radio"
                name={kind}
                checked={p === active}
                onChange={() => {
                  pick(d.id);
                }}
                // Arrow keys would switch engines while moving through the list.
                onKeyDown={(e) => {
                  if (e.key.startsWith('Arrow')) e.preventDefault();
                }}
                className="peer pointer-events-none absolute opacity-0"
              />
              <Words title={d.name} note={d.summary} />
              <span className="flex flex-none gap-1.5">
                {p.location === 'network' && <Badge tone="wait">Online</Badge>}
                <Badge tone={r.tone}>{r.label}</Badge>
              </span>
              <Glyph
                name="check"
                className="text-text opacity-0 transition-opacity peer-checked:opacity-100"
              />
            </label>
          );
        })}
      </Group>
      {active && <EngineOptions kind={kind} list={list} p={active} />}
    </>
  );
}

function EngineOptions({ kind, list, p }: { kind: Kind; list: ProviderInfo[]; p: ProviderInfo }) {
  const { settings: s, save } = useStore();
  const d = p.descriptor;
  const online = p.location === 'network';
  const others = list.filter((x) => x.descriptor.id !== d.id);
  if (!d.fields.length && !online && !others.length) return null;
  return (
    <Group title={`${d.name} settings`}>
      <div className="flex flex-col gap-4 p-4">
        {d.fields.map((f) => (
          <OptionField key={f.key} p={p} field={f} />
        ))}
        {online && <p className="text-[13px] text-warn">Online: speech or text is sent to this address.</p>}
        {online && !s.allow_network && (
          <p className="text-[13px] text-warn">Allow online engines is off, so this engine will not start.</p>
        )}
        {others.length > 0 && (
          <Field label="Fallback if it fails">
            {(id) => (
              <Select
                id={id}
                wide
                options={[
                  ['', 'None'],
                  ...others.map((x): [string, string] => [x.descriptor.id, x.descriptor.name]),
                ]}
                value={s[kind][1] ?? ''}
                onChange={(v) => void save({ [kind]: v ? [d.id, v] : [d.id] })}
              />
            )}
          </Field>
        )}
      </div>
    </Group>
  );
}

/** One field a provider describes, drawn by its kind. */
function OptionField({ p, field: f }: { p: ProviderInfo; field: FieldInfo }) {
  const { settings: s, save, load, report } = useStore();
  // Bumped after a secret is stored, so its field empties instead of keeping the typed key.
  const [stored, setStored] = useState(0);
  const d = p.descriptor;
  const value = s.options[d.id]?.[f.key] ?? f.default;
  const set = (v: string) =>
    void save({ options: { ...s.options, [d.id]: { ...s.options[d.id], [f.key]: v } } }, true);

  return (
    <Field label={f.label}>
      {(id) => {
        switch (f.kind.type) {
          case 'secret':
            return (
              <CommitInput
                key={stored}
                id={id}
                type="password"
                autoComplete="off"
                placeholder={p.stored_secrets.includes(f.key) ? 'Saved securely' : 'Empty'}
                onCommit={(v) => {
                  commands
                    .setSecret(d.id, f.key, v)
                    .then(() => {
                      setStored((n) => n + 1);
                      return load();
                    })
                    .catch(report);
                }}
              />
            );
          case 'choice':
            return (
              <Select
                id={id}
                wide
                options={f.kind.choices.map((c): [string, string] => [c.value, c.label])}
                value={value}
                onChange={set}
              />
            );
          case 'text':
            return (
              <CommitInput
                key={value}
                id={id}
                type="text"
                defaultValue={value}
                spellCheck={false}
                onCommit={set}
              />
            );
        }
      }}
    </Field>
  );
}

export function Engines() {
  const { snapshot, settings: s, save } = useStore();
  return (
    <>
      <Group title="Privacy">
        <Row title="Allow online engines" note="When off, speech and text never leave this computer.">
          <Switch checked={s.allow_network} onChange={(v) => void save({ allow_network: v }, true)} />
        </Row>
      </Group>
      <EngineList title="Speech recognition" kind="stt" list={snapshot.stt} />
      <EngineList title="Translation" kind="translators" list={snapshot.translators} />
    </>
  );
}
