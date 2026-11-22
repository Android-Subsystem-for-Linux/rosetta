package com.github.rosetta.core.parcel;

import android.os.Parcel;
import android.os.Parcelable;

import androidx.annotation.NonNull;

import java.io.Serializable;
import java.util.Objects;

public record Envelope<T extends Serializable>(@NonNull T payload) implements Parcelable {
    // The Java AIDL proxy uses one erased creator for every Envelope<T>.
    @SuppressWarnings("rawtypes")
    public static final Creator<Envelope> CREATOR = new Creator<>() {
        @Override
        @SuppressWarnings("deprecation") // The typed overload starts at API 33.
        public Envelope<Serializable> createFromParcel(Parcel source) {
            return new Envelope<>(Objects.requireNonNull(source.readSerializable()));
        }

        @Override
        public Envelope<?>[] newArray(int size) {
            return new Envelope<?>[size];
        }
    };

    @Override
    public int describeContents() {
        return 0;
    }

    @Override
    public void writeToParcel(@NonNull Parcel dest, int flags) {
        dest.writeSerializable(payload);
    }
}
