package com.github.rosetta.workers.parcel;

import android.os.Parcel;
import android.os.Parcelable;

import androidx.annotation.NonNull;
import com.google.protobuf.GeneratedMessage;

import java.util.Objects;

public record ParcelProtobufMessage<T extends GeneratedMessage>(@NonNull T protobuf) implements Parcelable {
    // The Java AIDL proxy uses one erased creator for every ParcelProtobufMessage<T>.
    @SuppressWarnings("rawtypes")
    public static final Creator<ParcelProtobufMessage> CREATOR = new Creator<>() {
        @Override
        @SuppressWarnings("deprecation") // The typed overload starts at API 33.
        public ParcelProtobufMessage<GeneratedMessage> createFromParcel(Parcel source) {
            return new ParcelProtobufMessage<>((GeneratedMessage) Objects.requireNonNull(source.readSerializable()));
        }

        @Override
        public ParcelProtobufMessage<?>[] newArray(int size) {
            return new ParcelProtobufMessage<?>[size];
        }
    };

    @Override
    public int describeContents() {
        return 0;
    }

    @Override
    public void writeToParcel(@NonNull Parcel dest, int flags) {
        dest.writeSerializable(protobuf);
    }
}
