# Keep JNI entry-point classes, nativePtr fields, and exception class (B-26)
-keep class org.mediavault.core.** { *; }
-keep class org.mediavault.shared.MvException {
    public <init>(java.lang.String);
    *;
}
