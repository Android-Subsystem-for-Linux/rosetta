package com.github.rosetta.workers.parcel;

import android.os.Parcel;
import android.os.Parcelable;

import androidx.annotation.NonNull;
import com.google.protobuf.GeneratedMessage;

import java.util.Objects;

public final class ParcelProtobuf<T extends GeneratedMessage> implements Parcelable {
    // The Java AIDL proxy uses one erased creator for every ParcelProtobuf<T>.
    @SuppressWarnings("rawtypes")
    public static final Parcelable.Creator<ParcelProtobuf> CREATOR = new Parcelable.Creator<>() {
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

    private final T protobuf;

    public ParcelProtobuf(@NonNull T protobuf) {
        this.protobuf = Objects.requireNonNull(protobuf);
    }

    @NonNull
    public T getProtobuf() {
        return protobuf;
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
