// Building blocks for a view. Each makes one kind of thing and knows nothing about settings.
import { useId, type ReactNode } from 'react';
import { Icon } from '../../shared/icons';
import { pageTitle } from '../../shared/SidebarWindow';

export function Heading({ title, text }: { title: string; text: string }) {
  return (
    <header>
      <h1 className={pageTitle}>{title}</h1>
      <p className="mt-1 text-sm leading-normal text-muted">{text}</p>
    </header>
  );
}

/** A titled panel of rows, one tone step above the window. */
export function Group({ title, note, children }: { title?: string; note?: string; children: ReactNode }) {
  return (
    <div>
      {title && <h2 className="mx-1 mb-2 text-[13px] font-semibold text-text-2">{title}</h2>}
      <div className="overflow-hidden rounded-row bg-surface [&>*+*]:border-t [&>*+*]:border-fill-2">
        {children}
      </div>
      {note && <p className="mx-1 mt-2 text-[13px] leading-normal text-muted">{note}</p>}
    </div>
  );
}

export const rowClass = 'relative flex min-h-14 w-full items-center gap-4 px-4 py-3 text-left';
export const rowHover = 'cursor-pointer [@media(hover:hover)]:hover:bg-fill-1';

export function Words({ title, note }: { title: string; note?: string | null }) {
  return (
    <span className="flex min-w-0 flex-1 flex-col gap-0.75">
      <span className="text-sm font-medium">{title}</span>
      {note && <span className="text-[13px] leading-snug text-muted">{note}</span>}
    </span>
  );
}

/** A label row makes the whole line clickable for its control. */
export function Row({ title, note, children }: { title: string; note?: string | null; children: ReactNode }) {
  return (
    <label className={`${rowClass} ${rowHover}`}>
      <Words title={title} note={note} />
      {children}
    </label>
  );
}

export function InfoRow({
  title,
  note,
  children,
}: {
  title: string;
  note?: string | null;
  children: ReactNode;
}) {
  return (
    <div className={rowClass}>
      <Words title={title} note={note} />
      {children}
    </div>
  );
}

export function LinkRow(props: {
  title: string;
  note?: string | null;
  onClick: () => void;
  end?: ReactNode;
}) {
  return (
    <button type="button" className={`${rowClass} ${rowHover}`} onClick={props.onClick}>
      <Words title={props.title} note={props.note} />
      {props.end}
      <Icon name="chevron" className="text-muted" />
    </button>
  );
}

/** A control with its label above it, on its own lines inside a group. */
export function Stack({ children }: { children: ReactNode }) {
  return <div className="flex flex-col gap-2.5 px-4 pt-3.5 pb-4">{children}</div>;
}

/** A labelled control on its own lines, for engine options. */
export function Field({
  label,
  children,
  note,
}: {
  label: string;
  children: (id: string) => ReactNode;
  note?: string;
}) {
  const id = useId();
  return (
    <div className="flex flex-col gap-2">
      <label htmlFor={id} className="text-sm font-medium">
        {label}
      </label>
      {children(id)}
      {note && <p className="text-[13px] leading-snug text-muted">{note}</p>}
    </div>
  );
}
