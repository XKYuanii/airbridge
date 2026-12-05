import React from 'react'
import { createRoot } from 'react-dom/client'
import './styles.css'
import { MobileDropApp } from './components/MobileDropApp'

const container = document.getElementById('root')
if (container) {
  createRoot(container).render(<MobileDropApp />)
}
