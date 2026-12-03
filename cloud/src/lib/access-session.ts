export const ACCESS_REQUIRED = 'Your Cloudflare Access session has ended. Sign in again to continue.'
export const ACCESS_EVENT = 'kielbox-access-required'

export function reportAccessError(error: unknown) {
  if (typeof window !== 'undefined' && error instanceof Error && error.message === ACCESS_REQUIRED) {
    window.dispatchEvent(new Event(ACCESS_EVENT))
  }
}
