// Only lite's release and staging modes supply LiteValue. Staging targets ES2017.
const value: LiteValue = 1;
const bigintValue: bigint = 1n;

@Entry
@Component
struct Index {
  build() {
    Text(value.toString())
  }
}
