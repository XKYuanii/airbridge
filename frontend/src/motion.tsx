import React, { useEffect, useLayoutEffect, useRef, useState } from 'react'

export type PresenceStage = 'enter' | 'entered' | 'exit'

function prefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  )
}

/**
 * High-refresh-rate (120Hz / 144Hz / 240Hz) mount + exit hook.
 */
export function useAnimatedPresence(isOpen: boolean, exitDurationMs = 115): {
  mounted: boolean
  stage: PresenceStage
} {
  const [mounted, setMounted] = useState(isOpen)
  const [stage, setStage] = useState<PresenceStage>(isOpen ? 'entered' : 'exit')

  useEffect(() => {
    const reduced = prefersReducedMotion()
    if (isOpen) {
      setMounted(true)
      if (reduced) {
        setStage('entered')
        return
      }
      setStage('enter')
      const raf = window.requestAnimationFrame(() => {
        setStage('entered')
      })
      return () => window.cancelAnimationFrame(raf)
    } else if (mounted) {
      if (reduced) {
        setStage('exit')
        setMounted(false)
        return
      }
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
 * Equal-column pure-GPU `translate3d` segmented control (zero layout `width` animation!).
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
  const activeIdx = Math.max(
    0,
    options.findIndex(o => o.value === value),
  )
  const count = Math.max(1, options.length)

  return (
    <div
      className="segmented segmented-equal"
      role="tablist"
      aria-label={ariaLabel}
      style={{ gridTemplateColumns: `repeat(${count}, minmax(0, 1fr))` }}
    >
      <span
        aria-hidden="true"
        className="segmented-thumb"
        style={{
          width: `calc((100% - 4px) / ${count})`,
          transform: `translate3d(${activeIdx * 100}%, 0, 0)`,
        }}
      />
      {options.map(opt => {
        const active = opt.value === value
        return (
          <button
            key={opt.value}
            type="button"
            role="tab"
            aria-selected={active}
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

/**
 * Retains last non-null children while `exit` plays so closing drawers never jump empty!
 */
export function SmoothCollapse({
  open,
  children,
}: {
  open: boolean
  children: React.ReactNode
}) {
  const { mounted, stage } = useAnimatedPresence(open, 140)
  const lastChildrenRef = useRef<React.ReactNode>(children)
  if (open && children) {
    lastChildrenRef.current = children
  }
  if (!mounted) return null
  const expanded = stage === 'entered'
  return (
    <div className={`smooth-collapse${expanded ? ' expanded' : ''}`}>
      <div className="smooth-collapse-inner">{open ? children : lastChildrenRef.current}</div>
    </div>
  )
}
