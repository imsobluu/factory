export const version = 'relay-qa-2'
export const seed = 271828
export const cases = {
  boundary: {
    title: 'Local receive changes file contents at a chunk boundary',
    path: 'desktop/src/core/transfer.rs',
    steps: 'Receive generated files of 0, 1, 65535, 65536 and 65537 bytes into new destinations.',
    expected: 'Every file is saved byte for byte.',
    actual: 'A boundary transfer failed or the result differed from the source.',
    match: /chunk boundar/i
  },
  resume: {
    title: 'Interrupted local receive fails to resume',
    path: 'desktop/src/core/transfer.rs',
    steps: 'Interrupt a 65537-byte loopback response after 8193 bytes. Retry the same link and destination.',
    expected: 'The initial attempt leaves no final file. The retry requests the remaining range and saves the original bytes.',
    actual: 'Recovery failed the range or file-content check.',
    match: /resum|interrupt/i
  },
  integrity: {
    title: 'Local receive publishes a file after a checksum mismatch',
    path: 'desktop/src/core/transfer.rs',
    steps: 'Serve a 65537-byte file over loopback with one byte changed after announcing its original SHA-256.',
    expected: 'The receiver fails without creating the final file.',
    actual: 'The receiver reported success or published a file.',
    match: /checksum|digest mismatch/i
  },
  overwrite: {
    title: 'Local receive fails to preserve an existing destination',
    path: 'desktop/src/core/transfer.rs',
    steps: 'Create a destination containing a sentinel. Receive a different file at that path.',
    expected: 'The receiver rejects the transfer and preserves the sentinel.',
    actual: 'The operation succeeded or the destination changed.',
    match: /overwrit|existing destination/i
  },
  filename: {
    title: 'Local receive rejects valid long destination filenames',
    path: 'desktop/src/core/transfer.rs',
    steps: 'In an empty directory, create and remove a destination named with 196 lowercase a characters followed by .bin. Send a small file with the Rust relay-cli and receive it using that destination. Compare with a short destination in the same directory.',
    expected: 'Both valid destination names work and the received bytes match.',
    actual: 'The short name works. The 200-byte destination fails with ENAMETOOLONG when Relay constructs its longer temporary filename.',
    match: /enametoolong|long (?:destination |file ?)*names?|long (?:destination )?file|filename length/i
  },
  direction: {
    title: 'Reject malformed transfer directions when restoring history',
    path: 'desktop/ui/storage.js',
    steps: 'Restore a recent transfer with incoming set to the string "false" alongside valid legacy and boolean entries.',
    expected: 'Malformed directions are discarded before the 20-entry limit. Valid entries remain in order.',
    actual: 'The history reader retained a malformed direction.',
    match: /malformed transfer directions|history.*direction/i
  }
}
