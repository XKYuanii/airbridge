import React from 'react'
import { createRoot } from 'react-dom/client'
import './styles.css'
import { prefetchDesktopBootstrap } from './api'
import { DesktopApp } from './components/DesktopApp'
import { isTauriDesktop } from './desktop'

const params = new URLSearchParams(window.location.search)
if (!isTauriDesktop() && params.get('window') === 'capsule') {
  window.location.replace(`/capsule.html${window.location.search}`)
} else if (!isTauriDesktop() && params.get('mode') !== 'desktop') {
  window.location.replace(`/drop${window.location.search}`)
} else {
  prefetchDesktopBootstrap()
  const container = document.getElementById('root')
  if (container) {
    createRoot(container).render(<DesktopApp />)
  }
}
