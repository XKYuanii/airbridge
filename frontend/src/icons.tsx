import React from 'react'

export type IconName =
  | 'airdrop'
  | 'inbox'
  | 'outbox'
  | 'clock'
  | 'sliders'
  | 'search'
  | 'grid'
  | 'list'
  | 'plus'
  | 'eye'
  | 'copy'
  | 'folder'
  | 'external'
  | 'trash'
  | 'pin'
  | 'rotateCw'
  | 'rotateCcw'
  | 'close'
  | 'minimize'
  | 'maximize'
  | 'restore'
  | 'check'
  | 'phone'
  | 'laptop'
  | 'image'
  | 'video'
  | 'audio'
  | 'pdf'
  | 'text'
  | 'code'
  | 'archive'
  | 'file'
  | 'sun'
  | 'moon'
  | 'chevronLeft'
  | 'chevronRight'
  | 'link'
  | 'shield'
  | 'download'
  | 'send'
  | 'unarchive'
  | 'sidebarRight'
  | 'checkSquare'

const iconElementCache = new Map<string, React.ReactElement>()

export function Icon({
  name,
  size = 17,
  className,
}: {
  name: IconName
  size?: number
  className?: string
}): React.ReactElement {
  const cacheKey = `${name}|${size}|${className || ''}`
  const hit = iconElementCache.get(cacheKey)
  if (hit) return hit
  const created = renderIconSvg(name, size, className)
  iconElementCache.set(cacheKey, created)
  return created
}

function renderIconSvg(
  name: IconName,
  size: number,
  className?: string,
): React.ReactElement {
  const p = {
    width: size,
    height: size,
    viewBox: '0 0 24 24',
    fill: 'none',
    stroke: 'currentColor',
    strokeWidth: 1.85,
    strokeLinecap: 'round' as const,
    strokeLinejoin: 'round' as const,
    className,
    'aria-hidden': true,
  }

  switch (name) {
    case 'airdrop':
      return (
        <svg {...p}>
          <path d="M6.2 17.4a8 8 0 1 1 11.6 0" />
          <path d="M8.8 14.7a4.5 4.5 0 1 1 6.4 0" />
          <path d="M12 13l-3.6 6h7.2L12 13z" fill="currentColor" stroke="none" />
        </svg>
      )
    case 'clock':
      return (
        <svg {...p}>
          <circle cx="12" cy="12" r="8.5" />
          <path d="M12 7.5V12l3 2" />
        </svg>
      )
    case 'inbox':
      return (
        <svg {...p}>
          <path d="M12 4v10m0 0-3.5-3.5M12 14l3.5-3.5" />
          <path d="M4.5 14.5v3a2.5 2.5 0 0 0 2.5 2.5h10a2.5 2.5 0 0 0 2.5-2.5v-3" />
        </svg>
      )
    case 'outbox':
      return (
        <svg {...p}>
          <path d="M12 14V4m0 0L8.5 7.5M12 4l3.5 3.5" />
          <path d="M4.5 14.5v3a2.5 2.5 0 0 0 2.5 2.5h10a2.5 2.5 0 0 0 2.5-2.5v-3" />
        </svg>
      )
    case 'sliders':
      return (
        <svg {...p}>
          <path d="M4 7h9m4 0h3M15 7a2 2 0 1 0 0 .01M4 17h3m4 0h9M9 17a2 2 0 1 0 0 .01M4 12h16" />
        </svg>
      )
    case 'search':
      return (
        <svg {...p}>
          <circle cx="11" cy="11" r="6.5" />
          <path d="m16 16 4 4" />
        </svg>
      )
    case 'grid':
      return (
        <svg {...p}>
          <rect x="4" y="4" width="6.5" height="6.5" rx="1.5" />
          <rect x="13.5" y="4" width="6.5" height="6.5" rx="1.5" />
          <rect x="4" y="13.5" width="6.5" height="6.5" rx="1.5" />
          <rect x="13.5" y="13.5" width="6.5" height="6.5" rx="1.5" />
        </svg>
      )
    case 'list':
      return (
        <svg {...p}>
          <path d="M8 6h12M8 12h12M8 18h12M4 6h.01M4 12h.01M4 18h.01" />
        </svg>
      )
    case 'plus':
      return (
        <svg {...p}>
          <path d="M12 5v14M5 12h14" />
        </svg>
      )
    case 'eye':
      return (
        <svg {...p}>
          <path d="M2.5 12S6 6 12 6s9.5 6 9.5 6-3.5 6-9.5 6-9.5-6-9.5-6Z" />
          <circle cx="12" cy="12" r="2.8" />
        </svg>
      )
    case 'copy':
      return (
        <svg {...p}>
          <rect x="9" y="9" width="10.5" height="10.5" rx="2.2" />
          <path d="M6.5 15H5.8A1.8 1.8 0 0 1 4 13.2V5.8A1.8 1.8 0 0 1 5.8 4h7.4A1.8 1.8 0 0 1 15 5.8v.7" />
        </svg>
      )
    case 'folder':
      return (
        <svg {...p}>
          <path d="M3.5 7A2.5 2.5 0 0 1 6 4.5h3.3a2 2 0 0 1 1.6.8l1.1 1.4h6A2.5 2.5 0 0 1 20.5 9.2v8.3A2.5 2.5 0 0 1 18 20H6a2.5 2.5 0 0 1-2.5-2.5V7Z" />
        </svg>
      )
    case 'external':
      return (
        <svg {...p}>
          <path d="M14 4h6v6M20 4l-8.5 8.5M11 6H6.5A2.5 2.5 0 0 0 4 8.5v9A2.5 2.5 0 0 0 6.5 20h9a2.5 2.5 0 0 0 2.5-2.5V13" />
        </svg>
      )
    case 'trash':
      return (
        <svg {...p}>
          <path d="M4.5 7h15M9.5 7V5.2c0-.7.5-1.2 1.2-1.2h2.6c.7 0 1.2.5 1.2 1.2V7m-8 0 .8 11.5a2 2 0 0 0 2 1.8h5.4a2 2 0 0 0 2-1.8L17.5 7" />
        </svg>
      )
    case 'pin':
      return (
        <svg {...p}>
          <path d="m15 4.5 4.5 4.5-3.2 3.2.7 4.3-4.8-4.8-4.7 4.8v-.1l4.7-4.7-4.7-4.8 4.3.7L15 4.5Z" />
        </svg>
      )
    case 'rotateCw':
      return (
        <svg {...p}>
          <path d="M20 11a8 8 0 1 0-2.1 5.4M20 6v5h-5" />
        </svg>
      )
    case 'rotateCcw':
      return (
        <svg {...p}>
          <path d="M4 11a8 8 0 1 1 2.1 5.4M4 6v5h5" />
        </svg>
      )
    case 'close':
      return (
        <svg {...p}>
          <path d="M6.5 6.5 17.5 17.5M17.5 6.5 6.5 17.5" />
        </svg>
      )
    case 'minimize':
      return (
        <svg {...p}>
          <path d="M6 12h12" />
        </svg>
      )
    case 'maximize':
      return (
        <svg {...p}>
          <rect x="5.5" y="5.5" width="13" height="13" rx="1.8" />
        </svg>
      )
    case 'restore':
      return (
        <svg {...p}>
          <rect x="5" y="8" width="11" height="11" rx="1.5" />
          <path d="M8.5 8V6.5A1.5 1.5 0 0 1 10 5h7.5A1.5 1.5 0 0 1 19 6.5V14a1.5 1.5 0 0 1-1.5 1.5H16" />
        </svg>
      )
    case 'check':
      return (
        <svg {...p}>
          <path d="m5 12.5 4.5 4.5L19 7.5" />
        </svg>
      )
    case 'phone':
      return (
        <svg {...p}>
          <rect x="6.5" y="3" width="11" height="18" rx="2.6" />
          <path d="M10.5 6h3" />
        </svg>
      )
    case 'laptop':
      return (
        <svg {...p}>
          <rect x="4" y="5" width="16" height="11" rx="2" />
          <path d="M2.5 18.5h19" />
        </svg>
      )
    case 'image':
      return (
        <svg {...p}>
          <rect x="3.5" y="4.5" width="17" height="15" rx="2.5" />
          <circle cx="8.8" cy="9.2" r="1.5" />
          <path d="m4.5 16.8 5-4.6 3.5 3.2 2.8-2.4 4.2 3.8" />
        </svg>
      )
    case 'video':
      return (
        <svg {...p}>
          <rect x="3.5" y="5" width="17" height="14" rx="2.5" />
          <path d="m10.2 9.2 5.3 2.8-5.3 2.8V9.2Z" fill="currentColor" stroke="none" />
        </svg>
      )
    case 'audio':
      return (
        <svg {...p}>
          <path d="M9 18V6.5l10-2V16" />
          <circle cx="6.5" cy="18" r="2.5" />
          <circle cx="16.5" cy="16" r="2.5" />
        </svg>
      )
    case 'pdf':
      return (
        <svg {...p}>
          <path d="M6.5 3.5h7.5l4.5 4.5v11.5a1.5 1.5 0 0 1-1.5 1.5h-10.5A1.5 1.5 0 0 1 5 19.5v-14.5A1.5 1.5 0 0 1 6.5 3.5Z" />
          <path d="M14 3.5V8h4.5M8.5 13h7M8.5 16.5h4.5" />
        </svg>
      )
    case 'text':
      return (
        <svg {...p}>
          <path d="M5 7h14M5 12h14M5 17h9" />
        </svg>
      )
    case 'code':
      return (
        <svg {...p}>
          <path d="m8.5 8-4 4 4 4m7-8 4 4-4 4m-2-10-3 12" />
        </svg>
      )
    case 'archive':
      return (
        <svg {...p}>
          <rect x="3.5" y="4.5" width="17" height="4" rx="1" />
          <path d="M5 8.5v10a1.5 1.5 0 0 0 1.5 1.5h11a1.5 1.5 0 0 0 1.5-1.5v-10M10 12.5h4" />
        </svg>
      )
    case 'sun':
      return (
        <svg {...p}>
          <circle cx="12" cy="12" r="4.2" />
          <path d="M12 3v2m0 14v2M3 12h2m14 0h2m-2.6-6.4-1.4 1.4M7 17l-1.4 1.4m0-12.8L7 7m10 10 1.4 1.4" />
        </svg>
      )
    case 'moon':
      return (
        <svg {...p}>
          <path d="M19.5 14.5A7.5 7.5 0 0 1 9.5 4.5a7.5 7.5 0 1 0 10 10Z" />
        </svg>
      )
    case 'chevronLeft':
      return (
        <svg {...p}>
          <path d="m14.5 6-6 6 6 6" />
        </svg>
      )
    case 'chevronRight':
      return (
        <svg {...p}>
          <path d="m9.5 6 6 6-6 6" />
        </svg>
      )
    case 'link':
      return (
        <svg {...p}>
          <path d="M10 13a4.5 4.5 0 0 0 6.4.4l2.3-2.3a4.5 4.5 0 0 0-6.4-6.4L11 6" />
          <path d="M14 11a4.5 4.5 0 0 0-6.4-.4l-2.3 2.3a4.5 4.5 0 0 0 6.4 6.4L13 18" />
        </svg>
      )
    case 'shield':
      return (
        <svg {...p}>
          <path d="M12 3.5 5 6.5v5.3c0 4.6 3 7.8 7 9.2 4-1.4 7-4.6 7-9.2V6.5l-7-3Z" />
        </svg>
      )
    case 'download':
      return (
        <svg {...p}>
          <path d="M12 4v11m0 0-4-4m4 4 4-4M4.5 19h15" />
        </svg>
      )
    case 'send':
      return (
        <svg {...p}>
          <path d="m20 4-9 9m9-9-5.8 16-3.2-7-7-3.2L20 4Z" />
        </svg>
      )
    case 'unarchive':
      return (
        <svg {...p}>
          <rect x="3.5" y="4.5" width="17" height="4" rx="1" />
          <path d="M5 8.5v10a1.5 1.5 0 0 0 1.5 1.5h11a1.5 1.5 0 0 0 1.5-1.5v-10" />
          <path d="M12 16v-5.5m0 0-2.5 2.5M12 10.5l2.5 2.5" />
        </svg>
      )
    case 'sidebarRight':
      return (
        <svg {...p}>
          <rect x="3.5" y="4.5" width="17" height="15" rx="2.4" />
          <path d="M14.5 4.5v15" />
        </svg>
      )
    case 'checkSquare':
      return (
        <svg {...p}>
          <rect x="4" y="4" width="16" height="16" rx="3.2" />
          <path d="m8.2 12.3 2.5 2.5 5.2-5.4" />
        </svg>
      )
    default:
      return (
        <svg {...p}>
          <path d="M6.5 3.5h7.5l4.5 4.5v11.5a1.5 1.5 0 0 1-1.5 1.5h-10.5A1.5 1.5 0 0 1 5 19.5v-14.5A1.5 1.5 0 0 1 6.5 3.5Z" />
          <path d="M14 3.5V8h4.5" />
        </svg>
      )
  }
}

export function kindIconName(kind: string): IconName {
  switch (kind) {
    case 'image':
      return 'image'
    case 'video':
      return 'video'
    case 'audio':
      return 'audio'
    case 'pdf':
      return 'pdf'
    case 'text':
      return 'text'
    case 'code':
      return 'code'
    case 'archive':
      return 'archive'
    default:
      return 'file'
  }
}
