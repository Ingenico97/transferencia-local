# Preserve JNA and UniFFI generated bindings for core_ffi
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
-keep class uniffi.core_ffi.** { *; }
-keep interface uniffi.core_ffi.** { *; }
-dontwarn java.awt.**
-dontwarn javax.naming.**
-dontwarn org.w3c.dom.**
