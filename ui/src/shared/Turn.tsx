// One subtitle turn as the caption and the Settings preview both draw it; shared/subtitle.css gives it its look.
// The caption leaves the lines empty and writes them itself (caption/turn.ts).
export function Turn(props: {
  role?: 'current' | 'previous';
  label?: string;
  original?: string;
  translation?: string;
}) {
  return (
    <div className="turn" data-role={props.role}>
      <p className="original">
        <span data-label={props.label}>{props.original}</span>
      </p>
      <p className="translation">
        <span data-label={props.label}>{props.translation}</span>
      </p>
    </div>
  );
}
