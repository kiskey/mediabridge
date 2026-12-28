# Keep JNI bridge classes and exception class for release shrinking (B-26)
-keep class org.mediavault.core.** { *; }
-keep class org.mediavault.shared.MvException {
    public <init>(java.lang.String);
    *;
}
