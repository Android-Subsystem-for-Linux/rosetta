#version 300 es
precision highp float;

const int MAX_SIDE_TAPS = 7;

uniform sampler2D uTexture;
uniform vec2 uTexelStep;
uniform int uSideTapCount;
uniform float uCenterWeight;
uniform float uOffsets[MAX_SIDE_TAPS];
uniform float uWeights[MAX_SIDE_TAPS];

in vec2 vTexCoord;
out vec4 fragColor;

void main() {
    vec4 sum = texture(uTexture, vTexCoord) * uCenterWeight;
    for (int i = 0; i < uSideTapCount; ++i) {
        vec2 offset = uTexelStep * uOffsets[i];
        sum += (texture(uTexture, vTexCoord + offset) +
            texture(uTexture, vTexCoord - offset)) * uWeights[i];
    }
    fragColor = sum;
}
