/** The mark of Atlas: a pointer that carries a ball, as Atlas carries the globe. Everything that shows it draws these two
 *  shapes, in a box of 28 by 28 with the tip at the top left. Its colour is `--mark` (styles/mark.css). */
export const MARK_POINTER = "M3 3 25 10.5A13 13 0 0 0 10.5 25Z";
export const MARK_BALL = { cx: 21.2, cy: 21.2, r: 4.9 };

export default function Mark({ size = 28 }: { size?: number }) {
  return (
    <svg className="mark" viewBox="0 0 28 28" width={size} height={size} aria-hidden="true">
      <path d={MARK_POINTER} />
      <circle {...MARK_BALL} />
    </svg>
  );
}
