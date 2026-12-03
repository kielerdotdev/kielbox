import { createCsrfMiddleware, createStart } from '@tanstack/react-start'
import { ACCESS_REQUIRED, reportAccessError } from './lib/access-session'

export const startInstance = createStart(() => ({
  requestMiddleware: [createCsrfMiddleware({ filter: ({ handlerType }) => handlerType === 'serverFn' })],
  serverFns: {
    fetch: async (input, init) => {
      const deadline = AbortSignal.timeout(20_000)
      const signal = init?.signal ? AbortSignal.any([init.signal, deadline]) : deadline
      let response: Response
      try {
        // Turning an Access redirect into a navigation here would discard unsaved UI state.
        response = await fetch(input, { ...init, signal, redirect: 'manual' })
      } catch (error) {
        if (deadline.aborted) throw new Error('The library did not respond in time. Try again.')
        throw error
      }
      if (response.status === 401 || response.type === 'opaqueredirect') {
        const error = new Error(ACCESS_REQUIRED)
        reportAccessError(error)
        throw error
      }
      return response
    },
  },
}))
