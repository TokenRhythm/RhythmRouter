import { useId } from 'react';

interface BrandLogoProps {
  size?: number;
  className?: string;
}

/**
 * RhythmRouter Brand Mark ("Pulse Split Ribbon" — B3):
 * - Rising white pulse stem smoothly splits tangentially into two routed lanes:
 *   violet (deep/flagship semantic route) & teal (fast/cache-preserving lane)
 * - Crisp 2-stroke geometry stays sharp down to 16px favicon and fills the squircle cleanly
 */
export function BrandLogo({ size = 26, className = '' }: BrandLogoProps) {
  const uid = useId().replace(/:/g, '');
  const bgId = `rr-bg-${uid}`;
  const upId = `rr-up-${uid}`;
  const dnId = `rr-dn-${uid}`;
  const glowId = `rr-glow-${uid}`;

  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 32 32"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      className={`shrink-0 ${className}`}
      aria-hidden="true"
    >
      <defs>
        <linearGradient id={bgId} x1="2" y1="2" x2="30" y2="30" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#1e1b2f" />
          <stop offset="52%" stopColor="#12141c" />
          <stop offset="100%" stopColor="#0a161a" />
        </linearGradient>
        <linearGradient id={upId} x1="7.2" y1="22.2" x2="23.4" y2="9.4" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#ffffff" />
          <stop offset="38%" stopColor="#ffffff" />
          <stop offset="72%" stopColor="#bfa6ff" />
          <stop offset="100%" stopColor="#8b5cf6" />
        </linearGradient>
        <linearGradient id={dnId} x1="7.2" y1="22.2" x2="23.4" y2="22.6" gradientUnits="userSpaceOnUse">
          <stop offset="0%" stopColor="#ffffff" />
          <stop offset="36%" stopColor="#ffffff" />
          <stop offset="70%" stopColor="#6ee7d8" />
          <stop offset="100%" stopColor="#14b8a6" />
        </linearGradient>
        <radialGradient
          id={glowId}
          cx="0"
          cy="0"
          r="1"
          gradientUnits="userSpaceOnUse"
          gradientTransform="translate(23.5 9.5) rotate(135) scale(18)"
        >
          <stop offset="0%" stopColor="#8b5cf6" stopOpacity="0.22" />
          <stop offset="100%" stopColor="#8b5cf6" stopOpacity="0" />
        </radialGradient>
      </defs>

      {/* Squircle Obsidian Container */}
      <rect x="1" y="1" width="30" height="30" rx="8.5" fill="#13141c" />
      <rect x="1" y="1" width="30" height="30" rx="8.5" fill={`url(#${bgId})`} />
      <rect x="1" y="1" width="30" height="30" rx="8.5" fill={`url(#${glowId})`} />
      <rect
        x="1.5"
        y="1.5"
        width="29"
        height="29"
        rx="8"
        stroke="rgba(255,255,255,0.14)"
        strokeWidth="1"
      />

      {/* Lower teal lane peeling organically off the shared white rising stem */}
      <path
        d="M 7.2 22.2 C 9.8 16.6 12.8 15.8 16.2 19.2 C 18.2 21.2 19.8 22.6 23.2 22.6"
        stroke={`url(#${dnId})`}
        strokeWidth="3.25"
        strokeLinecap="round"
      />

      {/* Upper violet lane sharing the exact white rising stem */}
      <path
        d="M 7.2 22.2 C 9.6 17.0 11.6 9.4 16.8 9.4 H 23.2"
        stroke={`url(#${upId})`}
        strokeWidth="3.3"
        strokeLinecap="round"
      />

      {/* Input & Routed Output Nodes */}
      <circle cx="7.2" cy="22.2" r="2.1" fill="#ffffff" />
      <circle cx="23.5" cy="9.4" r="2.35" fill="#a78bfa" />
      <circle cx="23.5" cy="22.6" r="2.35" fill="#2dd4bf" />
    </svg>
  );
}

export function BrandWordmark() {
  return (
    <span className="text-[14px] tracking-tight truncate leading-none select-none">
      <span className="font-bold text-[var(--foreground)]">Rhythm</span>
      <span className="font-medium text-[var(--muted-foreground)]">Router</span>
    </span>
  );
}
