// What you hear, what you read, and which engines do it.
import { languageName } from '../../shared/platform';
import type { ProviderInfo } from '../../shared/types';
import { Badge, Select } from '../components/Controls';
import { Field, Group, LinkRow } from '../components/Layout';
import { byName, provider, readiness } from '../providers';
import { useStore } from '../useSettings';

// A saved language the engine dropped stays visible, so the choice never changes silently.
const keep = (list: [string, string][], v: string): [string, string][] =>
  list.some(([x]) => x === v) ? list : [[v, `${languageName(v)} (not supported by this engine)`], ...list];

function EngineLink({ label, p }: { label: string; p: ProviderInfo | undefined }) {
  const open = () => {
    location.hash = 'engines';
  };
  if (!p)
    return (
      <LinkRow
        title={label}
        note="No engine installed."
        onClick={open}
        end={<Badge tone="bad">Missing</Badge>}
      />
    );
  const r = readiness(p);
  return (
    <LinkRow
      title={label}
      note={[p.descriptor.name, r.detail].filter(Boolean).join('. ')}
      onClick={open}
      end={<Badge tone={r.tone}>{r.label}</Badge>}
    />
  );
}

export function Translate() {
  const { snapshot, settings: s, save } = useStore();
  const stt = provider(snapshot.stt, s.stt[0]);
  const tr = provider(snapshot.translators, s.translators[0]);
  const spoken = byName(stt?.languages.tags ?? []);
  if (stt?.languages.can_detect) spoken.unshift(['', languageName(null)]);
  const target = byName(tr?.languages.tags ?? []);
  const source = s.source_language ?? '';

  return (
    <>
      <Group
        note={
          s.source_language
            ? undefined
            : 'Listens for a few seconds the first time; later it starts in the language it heard last.'
        }
      >
        <div className="grid grid-cols-[1fr_auto_1fr] items-end gap-3 p-4">
          <Field label="Spoken language">
            {(id) => (
              <Select
                id={id}
                wide
                options={keep(spoken, source)}
                value={source}
                onChange={(v) => void save({ source_language: v || null }, true)}
              />
            )}
          </Field>
          <svg
            viewBox="0 0 24 24"
            aria-hidden="true"
            className="mb-2.5 size-4 fill-none stroke-muted stroke-2 [stroke-linecap:round] [stroke-linejoin:round]"
          >
            <path d="M5 12h14M13 6l6 6-6 6" />
          </svg>
          <Field label="Translate to">
            {(id) => (
              <Select
                id={id}
                wide
                options={keep(target, s.target_language)}
                value={s.target_language}
                onChange={(v) => void save({ target_language: v }, true)}
              />
            )}
          </Field>
        </div>
      </Group>
      <Group title="Engines in use">
        <EngineLink label="Speech recognition" p={stt} />
        <EngineLink label="Translation" p={tr} />
      </Group>
    </>
  );
}
