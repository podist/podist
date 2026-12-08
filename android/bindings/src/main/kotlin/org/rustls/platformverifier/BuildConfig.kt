// SPDX-License-Identifier: GPL-3.0-or-later
package org.rustls.platformverifier

/**
 * Stands in for the BuildConfig of upstream's library module, which the vendored
 * CertificateVerifier.kt reads (D30). Always a release build here, so the compiler drops
 * the test-only branches.
 */
internal object BuildConfig {
    const val TEST = false
}
