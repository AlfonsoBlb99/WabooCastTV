# Keep rules for WabooCast TV release builds

# ass-kt registers JNI methods and constructs frames by their JVM names.
-keep class io.github.peerless2012.ass.* { *; }
-keep class com.sun.jna.** { *; }
-keep interface com.waboocast.tv.AssTuning { *; }

# JNA also exposes desktop window helpers, unused on Android.
-dontwarn java.awt.Component
-dontwarn java.awt.GraphicsEnvironment
-dontwarn java.awt.HeadlessException
-dontwarn java.awt.Window
