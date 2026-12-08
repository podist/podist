# R8 rules shipped to the app (01). Native code finds these classes and members by name.

# JNA: its native dispatcher looks classes and methods up reflectively.
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
-dontwarn java.awt.**

# UniFFI-generated bindings and NativeInit: called from Rust through JNA and JNI.
-keep class io.github.podist.app.core.** { *; }

# rustls-platform-verifier (vendored, D30): called from Rust over JNI. Upstream's rules,
# minus its app-wide -dontobfuscate and -keepattributes.
-keep class org.rustls.platformverifier.CertificateVerifier {
    verifyCertificateChain(
        android.content.Context,
        java.lang.String,
        java.lang.String,
        java.lang.String[],
        byte[],
        long,
        byte[][]
    );
}
-keep class org.rustls.platformverifier.StatusCode { *; }
-keep class org.rustls.platformverifier.VerificationResult { *; }
