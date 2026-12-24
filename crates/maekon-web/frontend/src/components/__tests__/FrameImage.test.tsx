import { fireEvent, screen } from '@testing-library/react'
import { describe, expect, it } from 'vitest'
import { renderWithProviders } from '../../__tests__/helpers/render-helpers'
import FrameImage from '../FrameImage'

function load(naturalWidth: number) {
  const image = screen.getByRole('img')
  Object.defineProperty(image, 'naturalWidth', { configurable: true, value: naturalWidth })
  fireEvent.load(image)
}

describe('FrameImage', () => {
  // #14609: such a picture is blurry on purpose, so the app has to say why.
  const note = /too small to read/i

  it.each([false, true])('says why a picture is unreadable (clickable: %s)', (clickable) => {
    renderWithProviders(
      <FrameImage imageUrl="/frames/1.webp" alt="Screen" onImageClick={clickable ? () => {} : undefined} />,
    )
    expect(screen.queryByText(note)).toBeNull()

    load(80)
    expect(screen.getByText(note)).toBeInTheDocument()

    load(81)
    expect(screen.queryByText(note)).toBeNull()
  })

  it('keeps thumbnails free of text', () => {
    renderWithProviders(<FrameImage imageUrl="/frames/1.webp" alt="Screen" compact />)
    load(80)
    expect(screen.queryByText(note)).toBeNull()
    expect(screen.getByRole('img')).toHaveAttribute('title', expect.stringMatching(note))
  })
})
