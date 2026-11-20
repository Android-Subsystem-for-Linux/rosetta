package com.github.rosetta.workers;
import android.os.ParcelFileDescriptor;
import com.github.rosetta.proto.hosted.ExecutorBootstrap;
import com.github.rosetta.workers.parcel.AssetFileResult;
import com.github.rosetta.workers.parcel.ExecutorBinding;
import com.github.rosetta.workers.parcel.ParcelProtobufMessage;
interface ISentryHost {
 AssetFileResult openAssetProxy(String name);
 ExecutorBinding spawnAddressSpace(in ParcelProtobufMessage<ExecutorBootstrap> resources, in ParcelFileDescriptor memoryFile, in ParcelFileDescriptor control, in ParcelFileDescriptor kill);
 void containerExited(int code);
}
