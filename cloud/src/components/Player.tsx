import { useEffect, useRef, useState } from 'react'
import type { ItemJson } from '../functions/types'
import { Button } from './ui/button'

/** Points straight at the same-origin media route, so the Access cookie and Range seeking just work. */
export function Player({ item }: { item: ItemJson }) {
  const [attempt, setAttempt] = useState(0)
  const [failed, setFailed] = useState(false)
  const [loading, setLoading] = useState(true)
  const image = useRef<HTMLImageElement>(null)
  const video = useRef<HTMLVideoElement>(null)
  const loaded = () => setLoading(false)
  const fail = () => { setFailed(true); setLoading(false) }
  useEffect(() => {
    // Media can finish before the server-rendered page hydrates.
    if (image.current?.complete) {
      if (image.current.naturalWidth > 0) setLoading(false)
      else { setFailed(true); setLoading(false) }
    } else if (video.current?.error) {
      setFailed(true)
      setLoading(false)
    } else if ((video.current?.readyState ?? 0) >= 1) {
      setLoading(false)
    }
  }, [attempt])
  if (failed) return (
    <div className="capture-player media-fallback" role="status">
      <p>This capture couldn’t be previewed. It may use a format your browser doesn’t support.</p>
      <div className="flex flex-wrap justify-center gap-2">
        <Button onClick={() => { setAttempt(attempt + 1); setFailed(false); setLoading(true) }}>Retry preview</Button>
        <a href={`${item.media_url}?download=1`} className="download-button">Download original</a>
      </div>
    </div>
  )
  if (item.content_type.startsWith('video/')) {
    return (
      <video
        controls
        ref={video}
        key={attempt}
        aria-label={item.title}
        aria-busy={loading}
        preload="metadata"
        poster={item.thumb_url ?? undefined}
        src={item.media_url}
        className="capture-player"
        onLoadedMetadata={loaded}
        onError={fail}
      />
    )
  }
  return <img ref={image} key={attempt} src={item.media_url} alt={item.title} aria-busy={loading} className="capture-player object-contain" onLoad={loaded} onError={fail} />
}
