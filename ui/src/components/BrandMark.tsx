export function BrandMark({ size = 18 }: { size?: number }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      fill="none"
      aria-hidden="true"
      className="shrink-0"
    >
      <rect
        x="3"
        y="3"
        width="58"
        height="58"
        rx="14"
        fill="#141417"
        stroke="#2E2E36"
        strokeWidth="2.5"
      />
      <path
        d="M32 16V39"
        stroke="#F4F4F5"
        strokeWidth="5.5"
        strokeLinecap="round"
      />
      <path
        d="M21 29.5L32 40.5L43 29.5"
        stroke="#F4F4F5"
        strokeWidth="5.5"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <rect x="18" y="46.5" width="20" height="4.5" rx="2.25" fill="#F4F4F5" />
      <rect x="41" y="46.5" width="5" height="4.5" rx="2.25" fill="#3B82F6" />
    </svg>
  );
}
