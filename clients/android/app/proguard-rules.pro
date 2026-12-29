# LAN Audio Cast R8 / ProGuard rules
-keepattributes *Annotation*,RuntimeVisibleAnnotations,InnerClasses,Signature,EnclosingMethod

# kotlinx.serialization DTOs & generated serializers under R8 full mode
-keepclassmembers class com.lanaudiocast.** {
    *** Companion;
}
-if @kotlinx.serialization.Serializable class **
-keepclassmembers class <1> {
    static <1>$serializer INSTANCE;
}
-keep,includedescriptorclasses class com.lanaudiocast.model.** { *; }
-keep,includedescriptorclasses class com.lanaudiocast.update.GitHubAssetDto { *; }
-keep,includedescriptorclasses class com.lanaudiocast.update.GitHubReleaseDto { *; }

# OkHttp / Okio platform warnings
-dontwarn org.conscrypt.**
-dontwarn org.bouncycastle.**
-dontwarn org.openjsse.**
