import React, { useEffect, useLayoutEffect, useRef, useState } from 'react'

export type PresenceStage = 'enter' | 'entered' | 'exit'

/**
 * High-refresh-rate (120Hz / 144Hz / 240Hz) mount + exit hook.
 * Uses a single rAF so transitions begin on the very next display vsync with zero extra latency.
 */
export function useAnimatedPresence(isOpen: boolean, exitDurationMs = 120): {
  mounted: boolean
  stage: PresenceStage
} {
  const [mounted, setMounted] = useState(isOpen)
  const [stage, setStage] = useState<PresenceStage>(isOpen ? 'entered' : 'exit')

  useEffect(() => {
    if (isOpen) {
      setMounted(true)
      setStage('enter')
      const raf = window.requestAnimationFrame(() => {
        setStage('entered')
      })
      return () => window.cancelAnimationFrame(raf)
    } else if (mounted) {
      setStage('exit')
      const timer = window.setTimeout(() => {
        setMounted(false)
      }, exitDurationMs)
      return () => window.clearTimeout(timer)
    }
  }, [isOpen, exitDurationMs, mounted])

  return { mounted, stage }
}

export interface SegmentOption<T extends string> {
  value: T
  label: React.ReactNode
  title?: string
}

/**
 * Compact macOS NSSegmentedControl with GPU-composited thumb translation.
 */
export function SlidingSegmented<T extends string>({
  options,
  value,
  onChange,
  ariaLabel,
  buttonStyle,
}: {
  options: SegmentOption<T>[]
  value: T
  onChange: (next: T) => void
  ariaLabel?: string
  buttonStyle?: React.CSSProperties
}) {
  const containerRef = useRef<HTMLDivElement>(null)
  const [thumb, setThumb] = useState<{ left: number; width: number; ready: boolean }>({
    left: 0,
    width: 0,
    ready: false,
  })

  const measure = () => {
    const el = containerRef.current
    if (!el) return
    const activeBtn = el.querySelector<HTMLButtonElement>('[data-seg-active="true"]')
    if (activeBtn) {
      setThumb({
        left: activeBtn.offsetLeft,
        width: activeBtn.offsetWidth,
        ready: true,
      })
    }
  }

  useLayoutEffect(() => {
    measure()
  }, [value, options.length])

  return (
    <div ref={containerRef} className="segmented segmented-sliding" role="tablist" aria-label={ariaLabel}>
      {thumb.ready && (
        <span
          aria-hidden="true"
          className="segmented-thumb"
          style={{
            width: `${thumb.width}px`,
            transform: `translate3d(${thumb.left}px, 0, 0)`,
          }}
        />
      )}
      {options.map(opt => {
        const active = opt.value === value
        return (
          <button
            key={opt.value}
            type="button"
            role="tab"
            aria-selected={active}
            data-seg-active={active ? 'true' : 'false'}
            title={opt.title}
            style={buttonStyle}
            className={active ? 'active' : ''}
            onClick={() => onChange(opt.value)}
          >
            {opt.label}
          </button>
        )
      })}
    </div>
  )
}

export function SmoothCollapse({
  open,
  children,
}: {
  open: boolean
  children: React.ReactNode
}) {
  const { mounted, stage } = useAnimatedPresence(open, 160)
  if (!mounted) return null
  const expanded = stage === 'entered'
  return (
    <div className={`smooth-collapse${expanded ? ' expanded' : ''}`}>
      <div className="smooth-collapse-inner">{children}</div>
    </div>
  )
}
