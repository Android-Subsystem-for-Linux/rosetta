package com.github.rosetta.workers.parcel;

import android.os.Parcel;
import android.os.Parcelable;

import androidx.annotation.NonNull;
import com.google.protobuf.GeneratedMessage;

import java.util.Objects;

public record ParcelProtobuf<T extends GeneratedMessage>(@NonNull T protobuf) implements Parcelable {
    // The Java AIDL proxy uses one erased creator for every ParcelProtobuf<T>.
    @SuppressWarnings("rawtypes")
    public static final Creator<ParcelProtobuf> CREATOR = new Creator<>() {
        @Override
        @SuppressWarnings("deprecation") // The typed overload starts at API 33.
        public ParcelProtobuf<GeneratedMessage> createFromParcel(Parcel source) {
            return new ParcelProtobuf<>((GeneratedMessage) source.readSerializable());
        }

        @Override
        public ParcelProtobuf<?>[] newArray(int size) {
            return new ParcelProtobuf<?>[size];
        }
    };

    public ParcelProtobuf {
        Objects.requireNonNull(protobuf);
    }

    @Override
    public int describeContents() {
        return 0;
    }

    @Override
    public void writeToParcel(@NonNull Parcel dest, int flags) {
        dest.writeSerializable(protobuf);
    }
}
