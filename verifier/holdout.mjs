import { JourneyFailure } from './controller.mjs'
import { requestProof } from './relay.mjs'

try {
  await requestProof({
    port: Number(process.argv[2]),
    challenge: process.env.FACTORY_CHALLENGE,
    evidenceDir: process.env.FACTORY_EVIDENCE_DIR,
  })
} catch (error) {
  process.exitCode = error instanceof JourneyFailure ? 1 : 3
}
