/**
 * A trusted host allocates a disposable guest and reports identity outside the
 * application. Only the host may resolve an artifact digest to a deployment.
 */
export function managedProfile({ slot, image, host, connect }) {
  const sessions = new Map()
  return {
    slot, image,
    async provision({ nonce, artifact, signal }) {
      const reservation = await host.acquire({ slot, nonce, image, artifact, signal })
      signal.throwIfAborted()
      const client = await connect(reservation, signal)
      if (signal.aborted) {
        await client.close()
        signal.throwIfAborted()
      }
      sessions.set(nonce, client)
      return { nonce, client }
    },
    inspect: ({ guest, signal }) => host.inspect({ slot, nonce: guest.nonce, signal }),
    seed: ({ guest, signal }) => host.seed({ slot, nonce: guest.nonce, signal }),
    async destroy({ nonce }) {
      const session = sessions.get(nonce)
      sessions.delete(nonce)
      try {
        await session?.close()
      } finally {
        await host.release({ slot, nonce })
      }
      return await host.isClean({ slot, nonce }) === true
    },
  }
}

export function browserProfile({ browserType, ...config }) {
  return managedProfile({
    ...config,
    async connect({ endpoint, origin }, signal) {
      const browser = await browserType.connect(endpoint)
      try {
        const context = await browser.newContext({ serviceWorkers: 'block' })
        const page = await context.newPage()
        signal.throwIfAborted()
        return { page, origin, close: () => browser.close() }
      } catch (error) {
        await browser.close()
        throw error
      }
    },
  })
}

export function deviceProfile({ remote, ...config }) {
  return managedProfile({
    ...config,
    async connect({ options }, signal) {
      signal.throwIfAborted()
      const driver = await remote(options)
      return { driver, close: () => driver.deleteSession() }
    },
  })
}
