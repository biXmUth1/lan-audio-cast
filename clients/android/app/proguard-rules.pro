# LAN Audio Cast R8 / ProGuard rules
-keepattributes *Annotation*,InnerClasses,Signature,EnclosingMethod

# kotlinx.serialization DTOs
-keepclassmembers class com.lanaudiocast.** {
    *** Companion;
}
-if @kotlinx.serialization.Serializable class **
-keepclassmembers class <1> {
    static <1>$serializer INSTANCE;
}

# OkHttp / Okio platform warnings
-dontwarn org.conscrypt.**
-dontwarn org.bouncycastle.**
-dontwarn org.openjsse.**
